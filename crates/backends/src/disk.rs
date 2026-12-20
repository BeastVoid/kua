//! Free disk space, for the safety checks.

use std::fs;
use std::path::Path;

use kua_core::{BackendError, BootFile, DiskSpace};

use crate::CommandRunner;

/// The files of `dir`, normally `/boot`, with their sizes. Unreadable ones are skipped.
pub fn boot_files(dir: &Path) -> Vec<BootFile> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            // Follows links, so that `vmlinuz` is the size of the kernel it points to.
            let metadata = fs::metadata(entry.path()).ok().filter(|m| m.is_file())?;
            Some(BootFile {
                name: entry.file_name().to_string_lossy().into_owned(),
                size: metadata.len(),
            })
        })
        .collect()
}

const DF: &str = "/usr/bin/df";

/// Reads the free space of `/boot` and `/`.
pub fn disk_space(runner: &dyn CommandRunner) -> Result<DiskSpace, BackendError> {
    let output = runner.run(DF, &["-P", "-B1", "/boot", "/"])?;
    if !output.success {
        return Err(BackendError::Command {
            program: DF.to_string(),
            message: output.stderr.trim().to_string(),
        });
    }
    parse(&output.stdout)
}

/// Parses the POSIX output of `df`, where the sizes are in bytes.
fn parse(output: &str) -> Result<DiskSpace, BackendError> {
    let mut lines = output.lines().skip(1);
    let (boot_free, boot_mount) = row(lines.next())?;
    let (root_free, _) = row(lines.next())?;

    Ok(DiskSpace {
        boot_free,
        // Without its own filesystem, `/boot` is reported as part of `/`.
        boot_separate: boot_mount != "/",
        root_free,
    })
}

/// The available bytes and the mount point of a line.
fn row(line: Option<&str>) -> Result<(u64, &str), BackendError> {
    let line = line.ok_or_else(|| BackendError::Parse("missing line".to_string()))?;
    let fields: Vec<&str> = line.split_whitespace().collect();
    // Filesystem, size, used, available, capacity, mount point.
    let available = fields.get(3).and_then(|value| value.parse().ok());
    match (available, fields.get(5)) {
        (Some(available), Some(mount)) => Ok((available, mount)),
        _ => Err(BackendError::Parse(line.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "Filesystem 1-blocks Used Available Capacity Mounted on\n";

    #[test]
    fn reads_a_separate_boot() {
        let output =
            format!("{HEADER}/dev/sda1 1000 400 600 40% /boot\n/dev/sda2 9000 1000 8000 11% /\n");
        let disk = parse(&output).unwrap();
        assert_eq!(disk.boot_free, 600);
        assert_eq!(disk.root_free, 8000);
        assert!(disk.boot_separate);
    }

    #[test]
    fn detects_boot_in_the_root_filesystem() {
        let output =
            format!("{HEADER}/dev/sda2 9000 1000 8000 11% /\n/dev/sda2 9000 1000 8000 11% /\n");
        assert!(!parse(&output).unwrap().boot_separate);
    }

    #[test]
    fn lists_the_files_with_their_sizes() {
        let dir = std::env::temp_dir().join(format!("kua-boot-{}", std::process::id()));
        fs::create_dir_all(dir.join("grub")).unwrap();
        fs::write(dir.join("vmlinuz-1.0"), [0; 10]).unwrap();

        let files = boot_files(&dir);
        let _ = fs::remove_dir_all(&dir);
        // Directories are skipped.
        assert_eq!(
            files,
            [BootFile {
                name: "vmlinuz-1.0".to_string(),
                size: 10
            }]
        );
        assert!(boot_files(&dir).is_empty());
    }

    #[test]
    fn rejects_unexpected_output() {
        assert!(parse("").is_err());
        assert!(parse(&format!("{HEADER}garbage\n")).is_err());
    }
}
