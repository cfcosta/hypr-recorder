use std::{
    env,
    path::{Path, PathBuf},
};

use tokio::fs;

use crate::{utils::run_async, Error, Result};

const DEFAULT_MODEL: &str = "Qwen/Qwen3-ASR-1.7B";

#[derive(Debug, Clone)]
pub struct Transcriber {
    model: String,
    language: Option<String>,
    device: String,
}

impl Default for Transcriber {
    fn default() -> Self {
        Self::new()
    }
}

impl Transcriber {
    pub fn new() -> Self {
        let model = env::var("QWEN_ASR_MODEL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_MODEL.to_string());

        let language = env::var("QWEN_ASR_LANGUAGE")
            .ok()
            .filter(|v| !v.trim().is_empty());

        let device = env::var("QWEN_ASR_DEVICE")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "cuda:0".to_string());

        Self {
            model,
            language,
            device,
        }
    }

    pub async fn transcribe(&self, audio_path: &Path) -> Result<PathBuf> {
        let output_path = audio_path.with_extension("txt");

        println!("Transcribing recording: {}", audio_path.display());
        println!("Using model: {}", self.model);

        let script = self.build_python_script(audio_path, &output_path);

        let output = run_async!("python3", "-c", &script).map_err(|err| {
            Error::Transcription(format!("Failed to run Qwen3-ASR: {err}"))
        })?;

        if output.is_failure() {
            return Err(Error::Transcription(format!(
                "Qwen3-ASR exited with status {}: {}",
                output.status,
                output.stderr.trim()
            )));
        }

        match fs::metadata(&output_path).await {
            Ok(metadata) if metadata.len() > 0 => {
                println!("Transcript ready: {}", output_path.display());
                Ok(output_path)
            }
            Ok(_) => Err(Error::Transcription(
                "Qwen3-ASR produced an empty transcript".to_string(),
            )),
            Err(e) => Err(Error::Transcription(format!(
                "Qwen3-ASR did not produce a transcript at {}: {}",
                output_path.display(),
                e
            ))),
        }
    }

    fn build_python_script(&self, audio_path: &Path, output_path: &Path) -> String {
        let audio_path_escaped = audio_path.display().to_string().replace('\\', "\\\\").replace('"', "\\\"");
        let output_path_escaped = output_path.display().to_string().replace('\\', "\\\\").replace('"', "\\\"");
        let model_escaped = self.model.replace('\\', "\\\\").replace('"', "\\\"");
        let device_escaped = self.device.replace('\\', "\\\\").replace('"', "\\\"");

        let language_arg = match &self.language {
            Some(lang) => format!("\"{}\"", lang.replace('\\', "\\\\").replace('"', "\\\"")),
            None => "None".to_string(),
        };

        format!(
            r#"
import torch
from qwen_asr import Qwen3ASRModel

model = Qwen3ASRModel.from_pretrained(
    "{model_escaped}",
    dtype=torch.bfloat16,
    device_map="{device_escaped}",
    max_inference_batch_size=1,
    max_new_tokens=4096,
)

results = model.transcribe(
    audio="{audio_path_escaped}",
    language={language_arg},
)

with open("{output_path_escaped}", "w", encoding="utf-8") as f:
    f.write(results[0].text)

print(f"Language detected: {{results[0].language}}")
print(f"Transcription saved to: {output_path_escaped}")
"#
        )
    }
}
