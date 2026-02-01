pub mod audio;
pub mod error;
pub mod input;
pub mod ipc;
pub mod notification;
pub mod paths;
pub mod recorder;
pub mod service;
pub mod transcriber;
pub mod utils;

pub use error::{Error, Result};
pub use transcriber::Transcriber;
