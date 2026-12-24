//! The one way Mora replaces a file: a synced temporary beside it, then a rename, so a crash or a
//! power cut leaves either the old file or the new one.
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

pub fn atomic_replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temp = path.with_extension(format!(
        "mora-{}.tmp",
        streamshift_relay::gen_publish_token()
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Saves one of Mora's own settings files, creating its folder first.
pub fn write_json(path: &Path, value: &impl serde::Serialize) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    atomic_replace(path, &serde_json::to_vec(value)?)
}

/// Keeps a file open the way a busy program does, so replacing it fails until this is dropped.
#[cfg(test)]
pub fn hold(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .unwrap()
}
