// SPDX-License-Identifier: Apache-2.0
//! The bundle: a tar of `krishiv.yaml` and the files it names. The same files give the same bytes on every
//! machine, so the version, the bytes' SHA-256, says what was deployed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::manifest::Project;
use crate::plan::Version;
use crate::{PROJECT_FILE, ProjectError};

const BLOCK: usize = 512;

/// A project's bytes, ready to upload.
pub(crate) struct Bundle {
    pub(crate) version: Version,
    pub(crate) tar: Vec<u8>,
    /// The packed files by name, as they were read for the tar.
    pub(crate) files: BTreeMap<String, Vec<u8>>,
}

/// Packs the project in the folder `root`.
pub(crate) fn pack(root: &Path, project: &Project) -> Result<Bundle, ProjectError> {
    let io = |path: &Path, source| ProjectError::Io {
        path: path.display().to_string(),
        source,
    };
    let inside = std::fs::canonicalize(root).map_err(|e| io(root, e))?;
    let mut names: BTreeSet<&str> = project.files().into_iter().map(|(_, file)| file).collect();
    names.insert(PROJECT_FILE);
    let mut tar = Vec::new();
    let mut files = BTreeMap::new();
    for name in names {
        let path = root.join(name);
        // A link in someone else's project must not upload a file of this machine.
        let real = std::fs::canonicalize(&path).map_err(|e| io(&path, e))?;
        if !real.starts_with(&inside) {
            return Err(ProjectError::Invalid {
                path: name.to_owned(),
                message: "is a link to a file outside the project".to_owned(),
            });
        }
        let bytes = std::fs::read(&real).map_err(|e| io(&path, e))?;
        let header = header(name, bytes.len()).ok_or_else(|| ProjectError::Invalid {
            path: name.to_owned(),
            message: "the path or the file is too long for a bundle".to_owned(),
        })?;
        tar.extend_from_slice(&header);
        tar.extend_from_slice(&bytes);
        tar.resize(tar.len().next_multiple_of(BLOCK), 0);
        files.insert(name.to_owned(), bytes);
    }
    tar.resize(tar.len() + 2 * BLOCK, 0);
    let version = Version::of(&tar);
    Ok(Bundle {
        version,
        tar,
        files,
    })
}

/// A ustar header of a plain file with no owner and no time; `None` when the name or the size does not fit.
fn header(name: &str, size: usize) -> Option<[u8; BLOCK]> {
    let (prefix, name) = if name.len() <= 100 {
        ("", name)
    } else {
        name.match_indices('/')
            .map(|(at, _)| (&name[..at], &name[at + 1..]))
            .find(|(prefix, rest)| prefix.len() <= 155 && rest.len() <= 100)?
    };
    let size = format!("{size:011o}");
    if size.len() > 11 {
        return None;
    }
    let mut block = [0_u8; BLOCK];
    let mut put = |at: usize, text: &str| {
        block[at..at + text.len()].copy_from_slice(text.as_bytes());
    };
    put(0, name);
    put(100, "0000644");
    put(108, "0000000");
    put(116, "0000000");
    put(124, &size);
    put(136, "00000000000");
    put(148, "        ");
    put(156, "0");
    put(257, "ustar\0");
    put(263, "00");
    put(345, prefix);
    let sum: u32 = block.iter().map(|b| u32::from(*b)).sum();
    block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    Some(block)
}

#[cfg(test)]
mod tests {
    use super::{Bundle, header, pack};
    use crate::manifest::Project;

    const YAML: &str = "format: 1\nproject: p\nresources:\n  compute/c: { size: small }\n  job/j:\n    \
                        compute: c\n    tasks:\n      a: { sql: sql/a.sql }\n      b: { sql: sql/a.sql }\n";

    fn write(dir: &std::path::Path, name: &str, text: &str) {
        std::fs::write(dir.join(name), text).unwrap_or_else(|e| unreachable!("{name}: {e}"));
    }

    fn project(dir: &std::path::Path) -> Project {
        std::fs::create_dir(dir.join("sql")).unwrap_or_else(|e| unreachable!("{e}"));
        write(dir, "krishiv.yaml", YAML);
        write(dir, "sql/a.sql", "SELECT 1\n");
        write(dir, ".env", "NAME=value\n");
        Project::open(dir).unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn packed(dir: &std::path::Path, project: &Project) -> Bundle {
        pack(dir, project).unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn temp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn the_same_files_are_the_same_version_anywhere() {
        let (one, two) = (temp(), temp());
        let a = packed(one.path(), &project(one.path()));
        let p = project(two.path());
        let b = packed(two.path(), &p);
        assert_eq!((&a.version, &a.tar), (&b.version, &b.tar));
        // Fixed bytes: a change here gives every deployed project a new version.
        assert_eq!(a.version.short(), "f9a988120aec");

        write(two.path(), "sql/a.sql", "SELECT 2\n");
        assert_ne!(a.version, packed(two.path(), &p).version);
    }

    #[test]
    fn the_tar_holds_the_project_file_and_what_it_names_once() {
        let dir = temp();
        let tar = packed(dir.path(), &project(dir.path())).tar;
        // Two files of a header and one block each, and the end.
        assert_eq!(tar.len(), 6 * 512);
        let name = |at: usize| {
            let end = tar[at..].iter().position(|b| *b == 0).unwrap_or(0);
            String::from_utf8_lossy(&tar[at..at + end]).into_owned()
        };
        assert_eq!(
            (name(0).as_str(), name(1024).as_str()),
            ("krishiv.yaml", "sql/a.sql")
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_system_tar_reads_it() {
        let (dir, out) = (temp(), temp());
        let file = out.path().join("b.tar");
        std::fs::write(&file, packed(dir.path(), &project(dir.path())).tar)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let status = std::process::Command::new("tar")
            .arg("-xf")
            .arg(&file)
            .arg("-C")
            .arg(out.path())
            .status()
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(status.success());
        let sql = std::fs::read_to_string(out.path().join("sql/a.sql"));
        assert_eq!(sql.ok().as_deref(), Some("SELECT 1\n"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_project_is_refused() {
        let (dir, other) = (temp(), temp());
        let p = project(dir.path());
        write(other.path(), "private.txt", "mine");
        let sql = dir.path().join("sql/a.sql");
        std::fs::remove_file(&sql).unwrap_or_else(|e| unreachable!("{e}"));
        std::os::unix::fs::symlink(other.path().join("private.txt"), &sql)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let e = pack(dir.path(), &p).err().map(|e| e.to_string());
        assert_eq!(
            e.as_deref(),
            Some("sql/a.sql: is a link to a file outside the project")
        );
    }

    #[test]
    fn a_long_path_is_split_or_refused() {
        let long = format!("{}/{}", "d".repeat(120), "f".repeat(90));
        let block = header(&long, 1).unwrap_or_else(|| unreachable!());
        assert_eq!(block[0..90], [b'f'; 90]);
        assert_eq!(block[345..465], [b'd'; 120]);
        assert!(header(&"f".repeat(101), 1).is_none());
        assert!(header("f", 1 << 33).is_none());
    }
}
