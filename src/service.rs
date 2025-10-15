use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use serde::{Deserialize, Serialize};
use tokio::{
    fs,
    sync::{Mutex, oneshot},
    time::{interval, sleep},
};
use wl_clipboard_rs::copy::{
    MimeType as ClipboardMimeType,
    Options as ClipboardOptions,
    Source as ClipboardSource,
};

use crate::{
    Error,
    Result,
    input::{Action, Input},
    notification::Notification,
    recorder::Recorder,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingResult {
    pub saved: bool,
    pub path: Option<PathBuf>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub enum State {
    #[default]
    Idle,
    Recording {
        started_at: SystemTime,
    },
}

pub struct RecordingService {
    state: Arc<Mutex<State>>,
}

impl Default for RecordingService {
    fn default() -> Self {
        Self::new()
    }
}

impl RecordingService {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(State::Idle)),
        }
    }

    pub async fn current_state(&self) -> State {
        self.state.lock().await.clone()
    }

    pub async fn start_recording(&self) -> Result<RecordingResult> {
        self.start_recording_internal(None).await
    }

    pub async fn start_recording_with_notifier(
        &self,
        notifier: oneshot::Sender<std::result::Result<(), String>>,
    ) -> Result<RecordingResult> {
        self.start_recording_internal(Some(notifier)).await
    }

    async fn start_recording_internal(
        &self,
        start_notifier: Option<
            oneshot::Sender<std::result::Result<(), String>>,
        >,
    ) -> Result<RecordingResult> {
        let started_at = SystemTime::now();

        {
            let mut state = self.state.lock().await;
            if !matches!(*state, State::Idle) {
                return Err(Error::RecordingInProgress);
            }
            *state = State::Recording { started_at };
        }

        let result = run_recording_session(start_notifier).await;

        {
            let mut state = self.state.lock().await;
            *state = State::Idle;
        }

        result
    }
}

async fn run_recording_session(
    start_notifier: Option<oneshot::Sender<std::result::Result<(), String>>>,
) -> Result<RecordingResult> {
    let mut start_notifier = start_notifier;

    let result = async {
        println!("Starting recording session");

        if std::env::var("HYPRLAND_INSTANCE_SIGNATURE").is_err() {
            eprintln!(
                "This application requires Hyprland. Please run it under Hyprland."
            );
            return Err(Error::HyprlandNotRunning);
        }

        let mut recorder = Recorder::new().await?;
        let mut notification = Notification::show()?;
        let mut key_handler = Input::new().await?;

        if let Err(e) = key_handler.register().await {
            eprintln!("Failed to register keybindings: {}", e);
            return Err(e);
        }

        recorder.start().await?;

        if let Some(tx) = start_notifier.take() {
            let _ = tx.send(Ok(()));
        }

        println!("Recording started. Press Enter to save, Esc to cancel.");

        let mut progress_interval = interval(Duration::from_millis(50));
        let mut last_update = Instant::now();

        let result = loop {
            tokio::select! {
                _ = progress_interval.tick() => {
                    let elapsed = recorder.elapsed().unwrap_or_default();

                    if elapsed >= Duration::from_secs(60) {
                        println!("Recording reached 1-minute limit, auto-saving");
                        cleanup_keybindings(&mut key_handler).await;
                        break save_recording(&mut recorder, &mut notification).await;
                    }

                    if last_update.elapsed() >= Duration::from_millis(100) {
                        if let Err(e) = notification.update(elapsed) {
                            eprintln!("Failed to update notification: {}", e);
                        }
                        last_update = Instant::now();
                    }

                    if !recorder.is_recording() {
                        println!("Recording stopped externally");
                        cleanup_keybindings(&mut key_handler).await;
                        break save_recording(&mut recorder, &mut notification).await;
                    }
                }

                key_result = key_handler.wait_for_input() => {
                    match key_result {
                        Ok(Action::Save) => {
                            println!("Save key pressed");
                            cleanup_keybindings(&mut key_handler).await;
                            break save_recording(&mut recorder, &mut notification).await;
                        }
                        Ok(Action::Cancel) => {
                            println!("Cancel key pressed");
                            cleanup_keybindings(&mut key_handler).await;
                            break cancel_recording(&mut recorder, &mut notification).await;
                        }
                        Err(e) => {
                            eprintln!("Key handler error: {}", e);
                            cleanup_keybindings(&mut key_handler).await;
                            let mut result = cancel_recording(&mut recorder, &mut notification).await?;
                            result.summary =
                                format!("Recording cancelled due to input error: {}", e);
                            break Ok(result);
                        }
                    }
                }
            }
        };

        if let Err(e) = key_handler.cleanup().await {
            eprintln!("Failed to cleanup keybindings: {}", e);
        }

        result
    }
    .await;

    if let Err(err) = &result {
        if let Some(tx) = start_notifier.take() {
            let _ = tx.send(Err(err.to_string()));
        }
    }

    result
}

async fn save_recording(
    recorder: &mut Recorder,
    notification: &mut Notification,
) -> Result<RecordingResult> {
    println!("Saving recording...");

    let recording_path = match recorder.stop().await? {
        Some(path) => path,
        None => {
            eprintln!("Recording did not produce any data");
            notification.complete(false)?;
            sleep(Duration::from_secs(2)).await;
            return Ok(RecordingResult {
                saved: false,
                path: None,
                summary: "Recording produced no data".into(),
            });
        }
    };

    println!("Recording saved to: {}", recording_path.display());

    let recording_bytes = fs::read(&recording_path).await?;

    ClipboardOptions::new().copy(
        ClipboardSource::Bytes(recording_bytes.into_boxed_slice()),
        ClipboardMimeType::Specific("video/mp4".into()),
    )?;

    println!("Recording copied to clipboard");

    notification.complete(true)?;

    sleep(Duration::from_secs(2)).await;

    let summary = format!("Recording saved to {}", recording_path.display());

    Ok(RecordingResult {
        saved: true,
        path: Some(recording_path),
        summary,
    })
}

async fn cancel_recording(
    recorder: &mut Recorder,
    notification: &mut Notification,
) -> Result<RecordingResult> {
    println!("Cancelling recording...");

    recorder.cancel().await?;

    notification.complete(false)?;

    sleep(Duration::from_secs(1)).await;

    Ok(RecordingResult {
        saved: false,
        path: None,
        summary: "Recording cancelled".into(),
    })
}

async fn cleanup_keybindings(key_handler: &mut Input) {
    if let Err(e) = key_handler.cleanup().await {
        eprintln!("Failed to cleanup keybindings: {}", e);
    }
}
