use std::{
    fmt,
    time::{Duration, SystemTime},
};

use clap::{Parser, Subcommand};
use hypr_recorder::{
    ipc::{self, ErrorCode, Request, Response},
    paths,
    service::{RecordingResult, State},
};
use tokio::net::UnixStream;

const EXIT_OK: i32 = 0;
const EXIT_DAEMON_ERROR: i32 = 2;
const EXIT_IPC_ERROR: i32 = 3;

#[derive(Parser)]
#[command(author, version, about = "Client for hypr-recorder daemon")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    Start {
        #[arg(long)]
        wait: bool,
    },
    Status,
    #[command(hide = true)]
    Shutdown,
}

#[tokio::main]
async fn main() {
    let exit_code = match run().await {
        Ok(()) => EXIT_OK,
        Err(ClientError::Daemon(message)) => {
            eprintln!("Daemon error: {}", message);
            EXIT_DAEMON_ERROR
        }
        Err(ClientError::Ipc(message)) => {
            eprintln!("IPC error: {}", message);
            EXIT_IPC_ERROR
        }
    };

    std::process::exit(exit_code);
}

async fn run() -> Result<(), ClientError> {
    let cli = Cli::parse();

    let command = cli.command.unwrap_or(Commands::Start { wait: false });

    match command {
        Commands::Start { wait } => start(wait).await,
        Commands::Status => status().await,
        Commands::Shutdown => shutdown().await,
    }
}

async fn start(wait: bool) -> Result<(), ClientError> {
    let mut stream = connect().await?;

    let request = Request::StartRecording {
        wait_for_result: wait,
    };
    ipc::write_message(&mut stream, &request)
        .await
        .map_err(|err| {
            ClientError::ipc(format!("Failed to send request: {}", err))
        })?;

    loop {
        let response: Response =
            ipc::read_message(&mut stream).await.map_err(|err| {
                ClientError::ipc(format!("Failed to read response: {}", err))
            })?;

        match response {
            Response::RecordingStarted { .. } => {
                println!("Recording started");
                if !wait {
                    break;
                }
            }
            Response::RecordingFinished { result } => {
                display_recording_result(&result);
                break;
            }
            Response::Error { code, message } => {
                return Err(ClientError::daemon(format!(
                    "{} ({})",
                    message,
                    format_error_code(code)
                )));
            }
            Response::Ack { message } => {
                println!("{}", message);
                break;
            }
            Response::Status { .. } => {}
        }
    }

    Ok(())
}

async fn status() -> Result<(), ClientError> {
    let mut stream = connect().await?;

    ipc::write_message(&mut stream, &Request::GetStatus)
        .await
        .map_err(|err| {
            ClientError::ipc(format!("Failed to send status request: {}", err))
        })?;

    match ipc::read_message::<_, Response>(&mut stream).await {
        Ok(Response::Status { state }) => {
            println!("{}", format_state(state));
            Ok(())
        }
        Ok(Response::Error { code, message }) => Err(ClientError::daemon(
            format!("{} ({})", message, format_error_code(code)),
        )),
        Ok(other) => Err(ClientError::ipc(format!(
            "Unexpected response: {:?}",
            other
        ))),
        Err(err) => Err(ClientError::ipc(format!(
            "Failed to read status response: {}",
            err
        ))),
    }
}

async fn shutdown() -> Result<(), ClientError> {
    let mut stream = connect().await?;

    ipc::write_message(&mut stream, &Request::Shutdown)
        .await
        .map_err(|err| {
            ClientError::ipc(format!(
                "Failed to send shutdown request: {}",
                err
            ))
        })?;

    match ipc::read_message::<_, Response>(&mut stream).await {
        Ok(Response::Ack { message }) => {
            println!("{}", message);
            Ok(())
        }
        Ok(Response::Error { code, message }) => Err(ClientError::daemon(
            format!("{} ({})", message, format_error_code(code)),
        )),
        Ok(other) => Err(ClientError::ipc(format!(
            "Unexpected response: {:?}",
            other
        ))),
        Err(err) => Err(ClientError::ipc(format!(
            "Failed to read shutdown response: {}",
            err
        ))),
    }
}

fn display_recording_result(result: &RecordingResult) {
    if result.saved {
        if let Some(path) = &result.path {
            println!("Recording saved: {}", path.display());
        } else {
            println!("{}", result.summary);
        }
    } else {
        println!("{}", result.summary);
    }
}

fn format_state(state: State) -> String {
    match state {
        State::Idle => "Daemon status: idle".into(),
        State::Recording { started_at } => {
            let since = SystemTime::now()
                .duration_since(started_at)
                .unwrap_or(Duration::from_secs(0));
            format!("Daemon status: recording ({}s elapsed)", since.as_secs())
        }
    }
}

fn format_error_code(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::Busy => "busy",
        ErrorCode::NotReady => "not-ready",
        ErrorCode::Ipc => "ipc",
        ErrorCode::Internal => "internal",
        ErrorCode::InvalidRequest => "invalid-request",
    }
}

async fn connect() -> Result<UnixStream, ClientError> {
    let socket = paths::socket_path().map_err(|err| {
        ClientError::ipc(format!("Failed to resolve socket path: {}", err))
    })?;

    UnixStream::connect(&socket).await.map_err(|err| {
        ClientError::ipc(format!("Failed to connect to daemon: {}", err))
    })
}

#[derive(Debug)]
enum ClientError {
    Daemon(String),
    Ipc(String),
}

impl ClientError {
    fn daemon(message: impl Into<String>) -> Self {
        ClientError::Daemon(message.into())
    }

    fn ipc(message: impl Into<String>) -> Self {
        ClientError::Ipc(message.into())
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::Daemon(message) => {
                write!(f, "daemon error: {}", message)
            }
            ClientError::Ipc(message) => write!(f, "ipc error: {}", message),
        }
    }
}
