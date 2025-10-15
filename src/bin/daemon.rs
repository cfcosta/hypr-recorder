use std::{io::ErrorKind, path::PathBuf, sync::Arc, time::SystemTime};

use hypr_recorder::{
    Result,
    ipc::{self, ErrorCode, Request, Response},
    paths,
    service::{RecordingResult, RecordingService},
};
use tokio::{
    fs,
    net::{UnixListener, UnixStream},
    signal,
    sync::{mpsc, oneshot, watch},
};

#[tokio::main]
async fn main() -> Result<()> {
    let socket_path = paths::socket_path()?;

    ensure_singleton(&socket_path).await?;

    let listener = UnixListener::bind(&socket_path)?;
    println!(
        "hypr-recorder daemon listening on {}",
        socket_path.display()
    );

    let service = Arc::new(RecordingService::new());

    let (command_tx, command_rx) = mpsc::unbounded_channel();
    let (session_event_tx, session_event_rx) = mpsc::unbounded_channel();
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let daemon = Daemon::new(
        service.clone(),
        command_rx,
        session_event_rx,
        session_event_tx.clone(),
        shutdown_tx.clone(),
    );

    let daemon_task = tokio::spawn(async move { daemon.run().await });

    spawn_signal_handler(command_tx.clone());

    loop {
        tokio::select! {
            biased;
            changed = shutdown_rx.changed() => {
                if changed.is_ok() && *shutdown_rx.borrow() {
                    println!("Shutdown requested, stopping accept loop");
                    break;
                }
            }
            accept_result = listener.accept() => {
                match accept_result {
                    Ok((stream, _)) => {
                        let tx = command_tx.clone();
                        tokio::spawn(async move {
                            handle_connection(stream, tx).await;
                        });
                    }
                    Err(err) if err.kind() == ErrorKind::Interrupted => {
                        continue;
                    }
                    Err(err) => {
                        eprintln!("Failed to accept client: {}", err);
                    }
                }
            }
        }
    }

    drop(command_tx);

    if let Err(err) = daemon_task.await {
        eprintln!("Daemon loop exited with error: {}", err);
    }

    if let Err(err) = fs::remove_file(&socket_path).await {
        if err.kind() != ErrorKind::NotFound {
            eprintln!(
                "Failed to remove socket {}: {}",
                socket_path.display(),
                err
            );
        }
    }

    println!("Daemon shutdown complete");
    Ok(())
}

async fn ensure_singleton(socket_path: &PathBuf) -> Result<()> {
    match UnixStream::connect(socket_path).await {
        Ok(_) => {
            println!(
                "hypr-recorder daemon already running at {}",
                socket_path.display()
            );
            std::process::exit(0);
        }
        Err(err) => {
            if err.kind() != ErrorKind::ConnectionRefused
                && err.kind() != ErrorKind::NotFound
            {
                eprintln!(
                    "Socket {} unavailable, assuming stale instance: {}",
                    socket_path.display(),
                    err
                );
            }
        }
    }

    if let Err(err) = fs::remove_file(socket_path).await {
        if err.kind() != ErrorKind::NotFound {
            return Err(err.into());
        }
    }

    Ok(())
}

fn spawn_signal_handler(command_tx: mpsc::UnboundedSender<DaemonCommand>) {
    let ctrl_c_tx = command_tx.clone();
    tokio::spawn(async move {
        if signal::ctrl_c().await.is_ok() {
            let _ = ctrl_c_tx.send(DaemonCommand::Client {
                request: Request::Shutdown,
                responder: None,
            });
        }
    });

    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        let term_tx = command_tx;
        tokio::spawn(async move {
            if let Ok(mut term) = signal(SignalKind::terminate()) {
                term.recv().await;
                let _ = term_tx.send(DaemonCommand::Client {
                    request: Request::Shutdown,
                    responder: None,
                });
            }
        });
    }
}

async fn handle_connection(
    mut stream: UnixStream,
    command_tx: mpsc::UnboundedSender<DaemonCommand>,
) {
    let request = match ipc::read_message::<_, Request>(&mut stream).await {
        Ok(request) => request,
        Err(err) => {
            eprintln!("Failed to read client request: {}", err);
            return;
        }
    };

    let (response_tx, mut response_rx) = mpsc::unbounded_channel();

    if command_tx
        .send(DaemonCommand::Client {
            request,
            responder: Some(response_tx),
        })
        .is_err()
    {
        eprintln!("Daemon command channel closed");
        return;
    }

    while let Some(response) = response_rx.recv().await {
        if let Err(err) = ipc::write_message(&mut stream, &response).await {
            eprintln!("Failed to write response: {}", err);
            break;
        }
    }
}

struct Daemon {
    service: Arc<RecordingService>,
    commands: mpsc::UnboundedReceiver<DaemonCommand>,
    session_events: mpsc::UnboundedReceiver<SessionEvent>,
    session_events_tx: mpsc::UnboundedSender<SessionEvent>,
    shutdown_notify: watch::Sender<bool>,
    shutdown_requested: bool,
    active: Option<ActiveRecording>,
}

struct ActiveRecording {
    waiters: Vec<mpsc::UnboundedSender<Response>>,
    task: tokio::task::JoinHandle<()>,
}

enum DaemonCommand {
    Client {
        request: Request,
        responder: Option<mpsc::UnboundedSender<Response>>,
    },
}

enum SessionEvent {
    Finished(Result<RecordingResult>),
}

impl Daemon {
    fn new(
        service: Arc<RecordingService>,
        commands: mpsc::UnboundedReceiver<DaemonCommand>,
        session_events: mpsc::UnboundedReceiver<SessionEvent>,
        session_events_tx: mpsc::UnboundedSender<SessionEvent>,
        shutdown_notify: watch::Sender<bool>,
    ) -> Self {
        Self {
            service,
            commands,
            session_events,
            session_events_tx,
            shutdown_notify,
            shutdown_requested: false,
            active: None,
        }
    }

    async fn run(mut self) {
        loop {
            if self.shutdown_requested && self.active.is_none() {
                break;
            }

            tokio::select! {
                Some(command) = self.commands.recv() => {
                    self.handle_command(command).await;
                }
                Some(event) = self.session_events.recv() => {
                    self.handle_session_event(event).await;
                }
                else => break,
            }
        }

        while let Some(event) = self.session_events.recv().await {
            self.handle_session_event(event).await;
        }
    }

    async fn handle_command(&mut self, command: DaemonCommand) {
        match command {
            DaemonCommand::Client { request, responder } => match request {
                Request::StartRecording { wait_for_result } => {
                    if let Some(tx) = responder {
                        self.start_recording(wait_for_result, tx).await;
                    }
                }
                Request::GetStatus => {
                    if let Some(tx) = responder {
                        self.send_status(tx).await;
                    }
                }
                Request::Shutdown => {
                    if let Some(tx) = responder {
                        let _ = tx.send(Response::Ack {
                            message: "Shutting down daemon".into(),
                        });
                    }
                    self.shutdown_requested = true;
                    let _ = self.shutdown_notify.send(true);
                }
            },
        }
    }

    async fn start_recording(
        &mut self,
        wait_for_result: bool,
        responder: mpsc::UnboundedSender<Response>,
    ) {
        if self.shutdown_requested {
            let _ = responder.send(Response::Error {
                code: ErrorCode::NotReady,
                message: "Daemon is shutting down".into(),
            });
            return;
        }

        if self.active.is_some() {
            let _ = responder.send(Response::Error {
                code: ErrorCode::Busy,
                message: "Recording already in progress".into(),
            });
            return;
        }

        let started_at = SystemTime::now();
        let (started_tx, started_rx) = oneshot::channel();
        let service = Arc::clone(&self.service);
        let events_tx = self.session_events_tx.clone();

        let task = tokio::spawn(async move {
            let result =
                service.start_recording_with_notifier(started_tx).await;
            let _ = events_tx.send(SessionEvent::Finished(result));
        });

        match started_rx.await {
            Ok(Ok(())) => {
                let _ =
                    responder.send(Response::RecordingStarted { started_at });

                let mut waiters = Vec::new();
                if wait_for_result {
                    waiters.push(responder.clone());
                }

                self.active = Some(ActiveRecording { waiters, task });
            }
            Ok(Err(message)) => {
                let _ = responder.send(Response::Error {
                    code: ErrorCode::NotReady,
                    message,
                });
            }
            Err(_) => {
                let _ = responder.send(Response::Error {
                    code: ErrorCode::Internal,
                    message: "Failed to confirm recording start".into(),
                });
            }
        }
    }

    async fn send_status(&self, responder: mpsc::UnboundedSender<Response>) {
        let state = self.service.current_state().await;
        let _ = responder.send(Response::Status { state });
    }

    async fn handle_session_event(&mut self, event: SessionEvent) {
        match event {
            SessionEvent::Finished(result) => {
                if let Some(active) = self.active.take() {
                    if let Err(err) = active.task.await {
                        eprintln!(
                            "Recording task encountered an error: {}",
                            err
                        );
                    }

                    match result {
                        Ok(recording_result) => {
                            println!("{}", recording_result.summary);
                            for waiter in active.waiters {
                                let _ =
                                    waiter.send(Response::RecordingFinished {
                                        result: recording_result.clone(),
                                    });
                            }
                        }
                        Err(err) => {
                            eprintln!("Recording failed: {}", err);
                            let message = err.to_string();
                            for waiter in active.waiters {
                                let _ = waiter.send(Response::Error {
                                    code: ErrorCode::Internal,
                                    message: message.clone(),
                                });
                            }
                        }
                    }
                } else {
                    eprintln!(
                        "Received recording event with no active session"
                    );
                }
            }
        }
    }
}
