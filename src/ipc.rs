use std::{io, time::SystemTime};

use bincode::Options;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::{
    Error,
    Result,
    service::{RecordingResult, State},
};

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    StartRecording { wait_for_result: bool },
    GetStatus,
    Shutdown,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Response {
    Ack { message: String },
    RecordingStarted { started_at: SystemTime },
    RecordingFinished { result: RecordingResult },
    Status { state: State },
    Error { code: ErrorCode, message: String },
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy)]
pub enum ErrorCode {
    Busy,
    NotReady,
    Ipc,
    Internal,
    InvalidRequest,
}

pub async fn write_message<W, T>(writer: &mut W, value: &T) -> Result<()>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let serialized = bincode_config().serialize(value)?;

    let len = u32::try_from(serialized.len()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidData, "payload too large")
    })?;

    writer.write_all(&len.to_ne_bytes()).await?;
    writer.write_all(&serialized).await?;
    writer.flush().await?;

    Ok(())
}

pub async fn read_message<R, T>(reader: &mut R) -> Result<T>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_ne_bytes(len_buf) as usize;

    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;

    bincode_config().deserialize(&payload).map_err(Error::from)
}

fn bincode_config() -> impl Options {
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_little_endian()
}
