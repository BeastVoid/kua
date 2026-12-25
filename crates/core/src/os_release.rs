//! Parser for the os-release file format.

/// Fields of `/etc/os-release` that KUA uses.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct OsRelease {
    pub id: String,
    pub id_like: Vec<String>,
    pub pretty_name: String,
}

impl OsRelease {
    pub fn parse(content: &str) -> Self {
        let mut release = Self::default();
        for line in content.lines() {
            let Some((key, value)) = line.trim().split_once('=') else {
                continue;
            };
            let value = value.trim_matches(|c| c == '"' || c == '\'');
            match key {
                "ID" => release.id = value.to_string(),
                "ID_LIKE" => {
                    release.id_like = value.split_whitespace().map(String::from).collect();
                }
                "PRETTY_NAME" => release.pretty_name = value.to_string(),
                _ => {}
            }
        }
        release
    }

    /// The distro ID followed by the IDs it derives from.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&self.id)
            .chain(&self.id_like)
            .map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_and_unquoted_values() {
        let release = OsRelease::parse(
            "# comment\nID=linuxmint\nID_LIKE=\"ubuntu debian\"\nPRETTY_NAME=\"Linux Mint 22\"\n",
        );
        assert_eq!(release.id, "linuxmint");
        assert_eq!(release.id_like, ["ubuntu", "debian"]);
        assert_eq!(release.pretty_name, "Linux Mint 22");
    }

    #[test]
    fn ignores_invalid_lines() {
        assert_eq!(OsRelease::parse("garbage\n\n"), OsRelease::default());
    }
}
