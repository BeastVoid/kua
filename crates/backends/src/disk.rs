//! Free disk space, for the safety checks.

use std::fs;
use std::path::Path;

use kua_core::{Area, AreaSpace, BackendError, BootFile, DiskSpace};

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

/// The places a kernel change writes to, and the path whose filesystem holds each.
const AREAS: [(Area, &str); 4] = [
    (Area::Boot, "/boot"),
    (Area::Usr, "/usr"),
    (Area::Var, "/var"),
    (Area::Root, "/"),
];

/// Reads the free space of the filesystems of `/boot`, `/usr`, `/var` and `/`, with one
/// call of `df`. A path that does not exist, such as `/boot` on a system that boots
/// without it, is left out, and so is not checked.
pub fn disk_space(runner: &dyn CommandRunner) -> Result<DiskSpace, BackendError> {
    let present: Vec<(Area, &str)> = AREAS
        .into_iter()
        .filter(|(_, path)| Path::new(path).exists())
        .collect();
    disk_space_of(runner, &present)
}

fn disk_space_of(
    runner: &dyn CommandRunner,
    areas: &[(Area, &str)],
) -> Result<DiskSpace, BackendError> {
    let mut args = vec!["-P", "-B1"];
    args.extend(areas.iter().map(|(_, path)| *path));
    let output = runner.run(DF, &args)?;
    if !output.success {
        return Err(BackendError::Command {
            program: DF.to_string(),
            message: output.stderr.trim().to_string(),
        });
    }
    let areas: Vec<Area> = areas.iter().map(|(area, _)| *area).collect();
    parse(&output.stdout, &areas)
}

/// Parses the POSIX output of `df`, where the sizes are in bytes. It has one line for each
/// path, in the order they were asked for.
fn parse(output: &str, areas: &[Area]) -> Result<DiskSpace, BackendError> {
    let lines: Vec<&str> = output.lines().skip(1).collect();
    if lines.len() != areas.len() {
        return Err(BackendError::Parse(format!(
            "{} lines for {} paths",
            lines.len(),
            areas.len()
        )));
    }

    let areas = areas
        .iter()
        .zip(lines)
        .map(|(area, line)| {
            let (free, mount_point) = row(line)?;
            Ok(AreaSpace {
                area: *area,
                mount_point,
                free,
            })
        })
        .collect::<Result<_, BackendError>>()?;
    Ok(DiskSpace { areas })
}

/// The available bytes and the mount point of a line.
fn row(line: &str) -> Result<(u64, String), BackendError> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    // Filesystem, size, used, available, capacity, mount point. The names can hold
    // spaces, so the line is read from the capacity, which follows three numbers.
    let is_capacity = |index: usize| {
        (fields[index].ends_with('%') || fields[index] == "-")
            && fields[index - 3..index]
                .iter()
                .all(|field| field.parse::<u64>().is_ok())
    };
    let capacity = (3..fields.len().saturating_sub(1)).find(|&index| is_capacity(index));
    let error = || BackendError::Parse(line.to_string());

    let index = capacity.ok_or_else(error)?;
    let available = fields[index - 1].parse().map_err(|_| error())?;
    Ok((available, fields[index + 1..].join(" ")))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use crate::CommandOutput;

    use super::*;

    const HEADER: &str = "Filesystem 1-blocks Used Available Capacity Mounted on\n";
    const ALL: [Area; 4] = [Area::Boot, Area::Usr, Area::Var, Area::Root];

    fn space(area: Area, mount_point: &str, free: u64) -> AreaSpace {
        AreaSpace {
            area,
            mount_point: mount_point.to_string(),
            free,
        }
    }

    #[test]
    fn reads_separate_filesystems() {
        let output = format!(
            "{HEADER}/dev/sda1 1000 400 600 40% /boot\n\
             /dev/sda3 5000 1000 4000 20% /usr\n\
             /dev/sda4 7000 1000 6000 14% /var\n\
             /dev/sda2 9000 1000 8000 11% /\n"
        );
        assert_eq!(
            parse(&output, &ALL).unwrap().areas,
            [
                space(Area::Boot, "/boot", 600),
                space(Area::Usr, "/usr", 4000),
                space(Area::Var, "/var", 6000),
                space(Area::Root, "/", 8000),
            ]
        );
    }

    #[test]
    fn reports_the_root_filesystem_for_areas_without_their_own() {
        let root = "/dev/sda2 9000 1000 8000 11% /\n";
        let output = format!("{HEADER}{root}{root}{root}{root}");
        let disk = parse(&output, &ALL).unwrap();
        assert!(disk
            .areas
            .iter()
            .all(|a| a.mount_point == "/" && a.free == 8000));
    }

    #[test]
    fn reads_only_the_areas_that_were_asked_for() {
        let output = format!("{HEADER}/dev/sda2 9000 1000 8000 11% /\n");
        let disk = parse(&output, &[Area::Root]).unwrap();
        assert_eq!(disk.areas, [space(Area::Root, "/", 8000)]);
    }

    #[test]
    fn reads_names_with_spaces_and_a_missing_capacity() {
        let output = format!(
            "{HEADER}/dev/mapper/my vol 9000 1000 8000 11% /mnt/my data\n\
             tmpfs 0 0 0 - /var\n"
        );
        let disk = parse(&output, &[Area::Usr, Area::Var]).unwrap();
        assert_eq!(
            disk.areas,
            [
                space(Area::Usr, "/mnt/my data", 8000),
                space(Area::Var, "/var", 0)
            ]
        );
    }

    #[test]
    fn rejects_unexpected_output() {
        assert!(parse("", &ALL).is_err());
        assert!(parse(&format!("{HEADER}garbage\n"), &[Area::Root]).is_err());
        // Fewer or more lines than paths.
        let output = format!("{HEADER}/dev/sda2 9000 1000 8000 11% /\n");
        assert!(parse(&output, &ALL).is_err());
        assert!(parse(&output, &[]).is_err());
        // The numbers are not numbers.
        let output = format!("{HEADER}/dev/sda2 9000 x 8000 11% /\n");
        assert!(parse(&output, &[Area::Root]).is_err());
    }

    /// Answers `df` and remembers how it was called.
    struct FakeRunner {
        output: CommandOutput,
        calls: RefCell<Vec<Vec<String>>>,
    }

    impl FakeRunner {
        fn new(success: bool, stdout: &str) -> Self {
            Self {
                output: CommandOutput {
                    success,
                    stdout: stdout.to_string(),
                    stderr: "df: failed".to_string(),
                },
                calls: RefCell::default(),
            }
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, _program: &str, args: &[&str]) -> Result<CommandOutput, BackendError> {
            let args = args.iter().map(|arg| arg.to_string()).collect();
            self.calls.borrow_mut().push(args);
            Ok(self.output.clone())
        }
    }

    #[test]
    fn asks_df_once_for_all_the_paths() {
        let output =
            format!("{HEADER}/dev/sda1 1000 400 600 40% /boot\n/dev/sda2 9000 1000 8000 11% /\n");
        let runner = FakeRunner::new(true, &output);
        let areas = [(Area::Boot, "/boot"), (Area::Root, "/")];
        let disk = disk_space_of(&runner, &areas).unwrap();

        assert_eq!(runner.calls.borrow().len(), 1);
        assert_eq!(runner.calls.borrow()[0], ["-P", "-B1", "/boot", "/"]);
        assert_eq!(disk.areas[0], space(Area::Boot, "/boot", 600));
        assert_eq!(disk.areas[1], space(Area::Root, "/", 8000));
    }

    #[test]
    fn reports_a_failed_df() {
        let runner = FakeRunner::new(false, "");
        let error = disk_space_of(&runner, &[(Area::Root, "/")]).unwrap_err();
        assert!(matches!(error, BackendError::Command { .. }));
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
}
