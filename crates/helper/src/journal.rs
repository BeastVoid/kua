//! The log of the changes. It is written by root, so that users cannot alter it.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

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

pub fn append(path: &Path, line: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(line.as_bytes())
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

    #[test]
    fn appends_lines_and_creates_the_folder() {
        let dir = std::env::temp_dir().join(format!("kua-journal-{}", std::process::id()));
        let path = dir.join("nested").join("helper.log");
        append(&path, "one\n").unwrap();
        append(&path, "two\n").unwrap();
        let content = fs::read_to_string(&path).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(content, "one\ntwo\n");
    }
}
