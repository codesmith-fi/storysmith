//! Restricts which local files MCP tools may attach.

use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use crate::model::MAX_ATTACHMENT_BYTES;

/// A file that passed the checks and has been read into memory.
#[derive(Debug)]
pub struct LoadedFile {
    pub filename: String,
    pub data: Vec<u8>,
}

/// The directories attachments may be read from. Empty means path attachments are disabled.
#[derive(Debug, Default)]
pub struct AttachPolicy {
    dirs: Vec<PathBuf>,
}

impl AttachPolicy {
    /// Canonicalizes the configured directories. Entries that are not existing
    /// directories are left out and returned as warnings.
    pub fn new(dirs: impl IntoIterator<Item = PathBuf>) -> (Self, Vec<String>) {
        let mut policy = Self::default();
        let mut warnings = Vec::new();
        for dir in dirs {
            if dir.as_os_str().is_empty() {
                continue;
            }
            match dir.canonicalize() {
                Ok(real) if real.is_dir() => policy.dirs.push(real),
                _ => warnings.push(format!(
                    "attachment directory '{}' is not an existing directory, ignoring it",
                    dir.display()
                )),
            }
        }
        (policy, warnings)
    }

    pub fn dirs(&self) -> &[PathBuf] {
        &self.dirs
    }

    pub fn load(&self, path: &Path) -> Result<LoadedFile, String> {
        if self.dirs.is_empty() {
            return Err("File attachments are disabled. The user must set the allowed \
                        directories with TASKMANAGER_ATTACH_DIRS or --attach-dir in the MCP \
                        server configuration."
                .to_string());
        }

        // Resolves `..` and symlinks, so the checks apply to the file actually read.
        let real = path.canonicalize().map_err(|e| e.to_string())?;
        // Hidden entries are refused below an allowed directory; the directory itself may be hidden.
        let allowed = self.dirs.iter().any(|dir| {
            real.strip_prefix(dir).is_ok_and(|rest| {
                !rest.components().any(|c| {
                    matches!(c, Component::Normal(name) if name.as_encoded_bytes().starts_with(b"."))
                })
            })
        });
        if !allowed {
            let dirs: Vec<String> = self.dirs.iter().map(|d| d.display().to_string()).collect();
            return Err(format!(
                "Not allowed. Files must be inside one of these directories, and not hidden: {}",
                dirs.join(", ")
            ));
        }

        // Checked before opening: opening a FIFO would block.
        if !real.metadata().map_err(|e| e.to_string())?.is_file() {
            return Err("Not a regular file".to_string());
        }
        let mut data = Vec::new();
        File::open(&real)
            .and_then(|f| f.take(MAX_ATTACHMENT_BYTES as u64 + 1).read_to_end(&mut data))
            .map_err(|e| e.to_string())?;
        if data.len() > MAX_ATTACHMENT_BYTES {
            return Err(format!(
                "File is larger than the {} MB limit",
                MAX_ATTACHMENT_BYTES / (1024 * 1024)
            ));
        }

        let filename = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "attachment".to_string());
        Ok(LoadedFile { filename, data })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn allows_only_visible_regular_files_in_listed_dirs() {
        let root = tempdir().unwrap();
        let a = root.path().join("a");
        let b = root.path().join("b");
        let outside = root.path().join("a-outside");
        for dir in [&a, &b, &outside, &a.join(".ssh")] {
            fs::create_dir_all(dir).unwrap();
        }
        for file in [
            a.join("ok.txt"),
            b.join("ok.txt"),
            outside.join("secret.txt"),
            a.join(".env"),
            a.join(".ssh/key"),
        ] {
            fs::write(file, "x").unwrap();
        }

        let (policy, warnings) =
            AttachPolicy::new([a.clone(), b.clone(), root.path().join("missing")]);
        assert_eq!(warnings.len(), 1);

        assert_eq!(policy.load(&a.join("ok.txt")).unwrap().filename, "ok.txt");
        assert!(policy.load(&b.join("ok.txt")).is_ok());
        assert!(policy.load(&outside.join("secret.txt")).is_err());
        assert!(policy.load(&a.join("../a-outside/secret.txt")).is_err());
        assert!(policy.load(&a.join(".env")).is_err());
        assert!(policy.load(&a.join(".ssh/key")).is_err());
        assert!(policy.load(&a).is_err());

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(outside.join("secret.txt"), a.join("link.txt")).unwrap();
            symlink(a.join(".env"), a.join("env.txt")).unwrap();
            assert!(policy.load(&a.join("link.txt")).is_err());
            assert!(policy.load(&a.join("env.txt")).is_err());
        }

        // A hidden directory can be allowed by listing it.
        let (hidden, _) = AttachPolicy::new([a.join(".ssh")]);
        assert!(hidden.load(&a.join(".ssh/key")).is_ok());
    }

    #[test]
    fn enforces_size_limit_and_is_disabled_without_dirs() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("big.bin");
        let handle = File::create(&file).unwrap();
        let (policy, _) = AttachPolicy::new([dir.path().to_path_buf()]);

        handle.set_len(MAX_ATTACHMENT_BYTES as u64).unwrap();
        assert!(policy.load(&file).is_ok());
        handle.set_len(MAX_ATTACHMENT_BYTES as u64 + 1).unwrap();
        assert!(policy.load(&file).unwrap_err().contains("25 MB"));

        assert!(AttachPolicy::default().load(&file).unwrap_err().contains("disabled"));
    }
}
