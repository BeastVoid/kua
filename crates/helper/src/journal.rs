//! The log of the changes. It is written by root, so that users cannot alter it.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// `1970-01-01T00:00:00Z` style time, from the seconds since the epoch.
pub fn timestamp(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    // Days to a civil date, with the algorithm of Howard Hinnant.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_part = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_part + 2) / 5 + 1;
    let month = if month_part < 10 {
        month_part + 3
    } else {
        month_part - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);

    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// One line of the log. Spaces and control characters of `text` are replaced, so
/// that a name cannot add lines or fields.
pub fn line(seconds: u64, user: Option<u32>, text: &str) -> String {
    let user = user.map_or_else(|| "unknown".to_string(), |uid| uid.to_string());
    let text: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    format!("{} uid={user} {text}\n", timestamp(seconds))
}

/// The log is replaced by a new one when it reaches this size.
pub const MAX_SIZE: u64 = 1024 * 1024;

/// Only root reads the log: it holds user ids and what they changed.
#[cfg(unix)]
const FILE_MODE: u32 = 0o640;
#[cfg(unix)]
const DIR_MODE: u32 = 0o750;

/// The log file. When it is full, it becomes `<name>.1` and a new one starts, so it
/// never takes more than twice [`MAX_SIZE`] and needs no `logrotate`.
pub struct Journal {
    path: PathBuf,
    user: Option<u32>,
    max_size: u64,
}

impl Journal {
    /// `user` is who asked for the changes.
    pub fn new(path: &Path, user: Option<u32>) -> Self {
        Self::with_max_size(path, user, MAX_SIZE)
    }

    pub fn with_max_size(path: &Path, user: Option<u32>, max_size: u64) -> Self {
        Self {
            path: path.to_path_buf(),
            user,
            max_size,
        }
    }

    /// Adds a line. Fails if it could not be written, and the caller decides what
    /// that means.
    pub fn record(&self, seconds: u64, text: &str) -> io::Result<()> {
        self.create_folder()?;
        self.rotate_if_full();
        let line = line(seconds, self.user, text);

        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, FILE_MODE);
        let mut file = options.open(&self.path)?;
        // A file made by an older version or by hand keeps its mode otherwise.
        #[cfg(unix)]
        file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(FILE_MODE))?;
        file.write_all(line.as_bytes())
    }

    fn create_folder(&self) -> io::Result<()> {
        let Some(dir) = self.path.parent() else {
            return Ok(());
        };
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, DIR_MODE);
        builder.create(dir)
    }

    /// A failure to rotate is not worth losing the line for: the log just grows.
    fn rotate_if_full(&self) {
        let full = fs::metadata(&self.path).is_ok_and(|m| m.len() >= self.max_size);
        if full {
            let mut old = self.path.clone().into_os_string();
            old.push(".1");
            // Renaming over a file fails on some systems.
            let _ = fs::remove_file(&old);
            let _ = fs::rename(&self.path, &old);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_times() {
        assert_eq!(timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(timestamp(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(timestamp(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(timestamp(1_798_000_000), "2026-12-23T04:26:40Z");
    }

    #[test]
    fn keeps_a_line_to_one_line() {
        let line = line(0, Some(1000), "install evil\nresult ok");
        assert_eq!(
            line,
            "1970-01-01T00:00:00Z uid=1000 install evil result ok\n"
        );
        assert_eq!(line.matches('\n').count(), 1);
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kua-journal-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn appends_lines_and_creates_the_folder() {
        let dir = temp_dir("append");
        let path = dir.join("nested").join("helper.log");
        let journal = Journal::new(&path, Some(1000));
        journal.record(0, "one").unwrap();
        journal.record(1, "two").unwrap();
        let content = fs::read_to_string(&path).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(
            content,
            "1970-01-01T00:00:00Z uid=1000 one\n1970-01-01T00:00:01Z uid=1000 two\n"
        );
    }

    #[test]
    fn starts_a_new_log_when_it_is_full() {
        let dir = temp_dir("rotate");
        let path = dir.join("helper.log");
        let old = dir.join("helper.log.1");
        // Every line is longer than 30 bytes, so each one fills the log.
        let journal = Journal::with_max_size(&path, None, 30);

        journal.record(0, "first").unwrap();
        assert!(!old.exists());
        journal.record(0, "second").unwrap();
        journal.record(0, "third").unwrap();

        // Only one old log is kept: the newest line is in the log, the one before it in `.1`.
        let current = fs::read_to_string(&path).unwrap();
        let previous = fs::read_to_string(&old).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(current.contains("third"), "{current}");
        assert!(previous.contains("second"), "{previous}");
        assert!(!previous.contains("first"));
    }

    #[test]
    fn fails_when_the_log_cannot_be_written() {
        let dir = temp_dir("fails");
        fs::create_dir_all(&dir).unwrap();
        // A folder where the file should be.
        let path = dir.join("helper.log");
        fs::create_dir(&path).unwrap();
        let result = Journal::new(&path, None).record(0, "text");
        let _ = fs::remove_dir_all(&dir);
        assert!(result.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn only_root_can_read_the_log() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir("mode");
        let path = dir.join("kua").join("helper.log");
        let journal = Journal::new(&path, None);
        journal.record(0, "one").unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        // The folder is limited by the umask, which never adds permissions.
        assert_eq!(mode(&path) & !FILE_MODE, 0);
        assert_eq!(mode(path.parent().unwrap()) & !DIR_MODE, 0);

        // A log left open by an older version is closed.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
        journal.record(0, "two").unwrap();
        let tightened = mode(&path);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(tightened, FILE_MODE);
    }
}
