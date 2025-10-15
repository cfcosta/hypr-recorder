use std::{
    env,
    fs::{self, DirBuilder},
    path::{Path, PathBuf},
};

use crate::Result;

const SOCKET_NAME: &str = "hypr-recorder.sock";
const RUNTIME_SUBDIR: &str = "hypr-recorder";

pub fn socket_path() -> Result<PathBuf> {
    let dir = socket_dir()?;
    Ok(dir.join(SOCKET_NAME))
}

fn socket_dir() -> Result<PathBuf> {
    let base = runtime_dir().unwrap_or_else(|| PathBuf::from("/tmp"));
    let path = base.join(RUNTIME_SUBDIR);
    ensure_dir(&path)?;
    Ok(path)
}

fn runtime_dir() -> Option<PathBuf> {
    env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)
}

fn ensure_dir(path: &Path) -> Result<()> {
    if path.exists() {
        return Ok(());
    }

    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = fs::metadata(path)?;
        if metadata.permissions().mode() & 0o777 != 0o700 {
            let mut permissions = metadata.permissions();
            permissions.set_mode(0o700);
            fs::set_permissions(path, permissions)?;
        }
    }
    Ok(())
}
