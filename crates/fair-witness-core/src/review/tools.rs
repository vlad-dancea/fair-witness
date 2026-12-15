use std::fmt::Write as _;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use genai::chat::Tool;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::escape;
use crate::watcher::Filter;

use self::walk::{Entry, Folder, Found, Listing, walk};

mod walk;

/// The most lines one call lists. A longer list is cut there and continues from an offset.
const MAX_ENTRIES: usize = 200;
const MAX_READ: u64 = 16 * 1024;

pub(super) struct Tools {
    root: PathBuf,
    /// The project folder, opened once, so that a link in its place later is not followed.
    folder: Folder,
    filter: Filter,
    /// The change set under review, one line per change, which `list_changes` pages through.
    /// It holds only what the watcher reported, which its filter judged, and reads nothing, so
    /// it needs no walk.
    changes: Vec<String>,
}

#[derive(Deserialize)]
struct PathArgs {
    path: String,
}

#[derive(Deserialize)]
struct ListArgs {
    path: String,
    offset: Option<usize>,
}

#[derive(Deserialize)]
struct PageArgs {
    offset: Option<usize>,
}

impl Tools {
    /// Tools that read only inside `root` and only what `filter` keeps, about the change set
    /// that `changes` lists.
    pub(super) fn new(root: &Path, filter: Filter, changes: Vec<String>) -> Result<Self> {
        let root = crate::canonicalize(root)
            .with_context(|| format!("could not resolve {}", root.display()))?;
        let folder =
            Folder::open(&root).with_context(|| format!("could not open {}", root.display()))?;
        if !folder.is_at(&root) {
            bail!("{} was replaced while it was opened", root.display());
        }
        Ok(Self {
            root,
            folder,
            filter,
            changes,
        })
    }

    pub(super) fn definitions() -> Vec<Tool> {
        let path_schema = |description: &str| {
            let description = format!(
                "{description} Write names as the list of changes and list_dir show them, \
                 escapes included."
            );
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": description }
                },
                "required": ["path"]
            })
        };
        let offset = json!({
            "type": "integer",
            "minimum": 0,
            "description": format!(
                "How many lines to skip, 0 when left out. A list cut off after {MAX_ENTRIES} \
                 lines ends with the offset of the next page."
            )
        });
        let mut list_dir = path_schema("Folder relative to the project root; `.` for the root.");
        list_dir["properties"]["offset"] = offset.clone();
        vec![
            Tool::new("list_changes")
                .with_description(format!(
                    "List the changes in this change set, one per line, {MAX_ENTRIES} at a \
                     time. Use it when the first message counts paths instead of naming them."
                ))
                .with_schema(json!({
                    "type": "object",
                    "properties": { "offset": offset }
                })),
            Tool::new("list_dir")
                .with_description(format!(
                    "List a folder in the project, {MAX_ENTRIES} entries at a time: subfolders \
                     end in `/`, files show their size."
                ))
                .with_schema(list_dir),
            Tool::new("read_file")
                .with_description(format!(
                    "Read the start of a file in the project (up to {MAX_READ} bytes). \
                     For binary files, returns the size and first bytes instead."
                ))
                .with_schema(path_schema("File relative to the project root.")),
        ]
    }

    pub(super) fn call(&self, name: &str, args: &Value) -> Result<String, String> {
        match name {
            "list_changes" => {
                let PageArgs { offset } = arguments(args)?;
                page(
                    &self.changes,
                    offset.unwrap_or_default(),
                    name,
                    "(no changes)",
                )
            }
            "list_dir" => {
                let ListArgs { path, offset } = arguments(args)?;
                let found = self.find(&path)?;
                self.list_dir(&path, found, offset.unwrap_or_default())
            }
            "read_file" => {
                let PathArgs { path } = arguments(args)?;
                read_file(&path, self.find(&path)?.entry).map(|contents| contents.text)
            }
            _ => Err(format!("unknown tool `{name}`")),
        }
    }

    /// What `read_file` gives the model for the changed file at `path`.
    pub(super) fn read(&self, path: &Path) -> Result<String, String> {
        self.contents(path).map(|contents| contents.text)
    }

    pub(super) fn contents(&self, path: &Path) -> Result<Contents, String> {
        // As the model writes it, since the walk reads a backslash as an escape.
        let path = escape::path(path);
        read_file(&path, self.find(&path)?.entry)
    }

    /// What `path` leads to, if that is research data. Both the name, which the watcher and
    /// `list_dir` judge, and where a link in it leads must be.
    fn find(&self, path: &str) -> Result<Found, String> {
        let found = walk(&self.root, &self.folder, path)?;
        let is_dir = matches!(found.entry, Entry::Folder(_));
        if self
            .filter
            .hides_relative(&found.name, is_dir && !found.name_is_link)
            || self.filter.hides_relative(&found.real, is_dir)
        {
            // What the walk says of a path that is not there, so that the model cannot tell that
            // a hidden path exists. The system's code for a missing file is 2 on every platform.
            return Err(format!("{path}: {}", io::Error::from_raw_os_error(2)));
        }
        if self
            .filter
            .skips_relative(&found.name, is_dir && !found.name_is_link)
            || self.filter.skips_relative(&found.real, is_dir)
        {
            return Err(format!("{path} is not part of the research data"));
        }
        Ok(found)
    }

    fn list_dir(&self, path: &str, found: Found, offset: usize) -> Result<String, String> {
        let Entry::Folder(folder) = found.entry else {
            return Err(format!("{path} is not a folder"));
        };
        let mut lines: Vec<String> = folder
            .list()
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter_map(|(entry, kind)| {
                // Without following a link, as the watcher looks at it, and by both names, as
                // `find` judges the folder.
                let is_dir = matches!(kind, Some(Listing::Folder));
                let skips =
                    |parent: &Path| self.filter.skips_relative(&parent.join(&entry), is_dir);
                if skips(&found.name) || (found.real != found.name && skips(&found.real)) {
                    return None;
                }
                let name = escape::path(Path::new(&entry));
                Some(match kind {
                    Some(Listing::Folder) => format!("{name}/"),
                    Some(Listing::File(size)) => format!("{name} ({size} bytes)"),
                    Some(Listing::Other) => format!("{name} (not a regular file)"),
                    None => name,
                })
            })
            .collect();
        lines.sort();
        page(&lines, offset, "list_dir", "(empty folder)")
    }
}

fn arguments<T: DeserializeOwned>(args: &Value) -> Result<T, String> {
    T::deserialize(args).map_err(|e| format!("invalid arguments: {e}"))
}

/// At most `MAX_ENTRIES` of `lines` from `offset` on, and when there are more, how to have
/// `tool` show them. No lines at all read as `empty`.
fn page(lines: &[String], offset: usize, tool: &str, empty: &str) -> Result<String, String> {
    if lines.is_empty() && offset == 0 {
        return Ok(empty.to_string());
    }
    let rest = match lines.get(offset..) {
        Some(rest) if !rest.is_empty() => rest,
        _ => {
            return Err(format!(
                "offset {offset} is past the end: there are {} entries",
                lines.len()
            ));
        }
    };
    let mut text = rest[..rest.len().min(MAX_ENTRIES)].join("\n");
    if rest.len() > MAX_ENTRIES {
        let _ = write!(
            text,
            "\n… and {} more: call {tool} again with offset {} for the next page",
            rest.len() - MAX_ENTRIES,
            offset + MAX_ENTRIES
        );
    }
    Ok(text)
}

/// A file as `read_file` gives it.
pub(super) struct Contents {
    pub(super) text: String,
    /// Whether `text` gives the size and first bytes of a binary file instead of its start.
    pub(super) binary: bool,
    pub(super) size: u64,
}

fn read_file(path: &str, entry: Entry) -> Result<Contents, String> {
    let file = match entry {
        Entry::File(file) => file,
        Entry::Folder(_) => return Err(format!("{path} is a folder")),
        Entry::Link(_) | Entry::Other => {
            return Err(format!(
                "{path} is not a regular file, such as a pipe or a device"
            ));
        }
    };
    let size = file.metadata().map_err(|e| e.to_string())?.len();
    let mut head = Vec::new();
    file.take(MAX_READ)
        .read_to_end(&mut head)
        .map_err(|e| e.to_string())?;
    if head.contains(&0) {
        let mut magic = String::new();
        for byte in head.iter().take(16) {
            let _ = write!(magic, "{byte:02x} ");
        }
        return Ok(Contents {
            text: format!(
                "binary file, {size} bytes; starts with: {}",
                magic.trim_end()
            ),
            binary: true,
            size,
        });
    }
    let mut text = String::from_utf8_lossy(&head).into_owned();
    if size > MAX_READ {
        let _ = write!(text, "\n[truncated: showing {MAX_READ} of {size} bytes]");
    }
    Ok(Contents {
        text,
        binary: false,
        size,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::watcher::HiddenPaths;

    fn project() -> (tempfile::TempDir, Tools) {
        let dir = tempfile::tempdir().unwrap();
        let tools = project_in(dir.path());
        (dir, tools)
    }

    fn project_in(root: &Path) -> Tools {
        for (path, contents) in [
            ("data/a.csv", "id,name\n1,x\n"),
            (".fair-witness/credentials.toml", "secret"),
            (".fair-witness/ignore", "scratch/\nprivate.csv\n"),
            // As `fair-witness setup` in `data/` leaves it.
            ("data/.fair-witness/credentials.toml", "secret"),
            (".git/config", "url = https://token@example.org/lab.git\n"),
            ("scratch/tmp.csv", "id\n"),
            ("data/.a.csv.swp", "id\n"),
            ("data/.ipynb_checkpoints/a-checkpoint.csv", "id\n"),
        ] {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        Tools::new(root, Filter::new(root).unwrap(), Vec::new()).unwrap()
    }

    fn call(tools: &Tools, name: &str, path: &str) -> Result<String, String> {
        tools.call(name, &json!({ "path": path }))
    }

    #[test]
    fn reads_and_lists_the_research_data() {
        let (_dir, tools) = project();
        assert_eq!(
            call(&tools, "read_file", "data/a.csv").unwrap(),
            "id,name\n1,x\n"
        );
        // Without `.fair-witness/`, `.git/`, `scratch/` or `data/.fair-witness/`.
        assert_eq!(call(&tools, "list_dir", ".").unwrap(), "data/");
        assert_eq!(
            call(&tools, "list_dir", "data").unwrap(),
            "a.csv (12 bytes)"
        );
    }

    #[test]
    fn pages_through_a_large_folder() {
        let (dir, tools) = project();
        let raw = dir.path().join("data/raw");
        fs::create_dir(&raw).unwrap();
        for i in 0..299 {
            fs::write(raw.join(format!("{i:03}.csv")), "id\n").unwrap();
        }
        fs::write(raw.join("zzz-patients.csv"), "name\n").unwrap();
        let list = |offset: Value| {
            tools.call("list_dir", &json!({ "path": "data/raw", "offset": offset }))
        };

        let first = list(Value::Null).unwrap();
        let (first, cut) = first.rsplit_once('\n').unwrap();
        assert_eq!(
            cut,
            "… and 100 more: call list_dir again with offset 200 for the next page"
        );
        let mut entries: Vec<String> = (0..299).map(|i| format!("{i:03}.csv (3 bytes)")).collect();
        entries.push("zzz-patients.csv (5 bytes)".to_string());
        assert_eq!(
            format!("{first}\n{}", list(json!(200)).unwrap()),
            entries.join("\n")
        );
        assert_eq!(
            list(json!(300)),
            Err("offset 300 is past the end: there are 300 entries".to_string())
        );
        fs::create_dir(dir.path().join("data/empty")).unwrap();
        let empty = |offset| {
            tools.call(
                "list_dir",
                &json!({ "path": "data/empty", "offset": offset }),
            )
        };
        assert_eq!(empty(0), Ok("(empty folder)".to_string()));
        assert_eq!(
            empty(200),
            Err("offset 200 is past the end: there are 0 entries".to_string())
        );
    }

    #[test]
    #[cfg(unix)]
    fn refuses_paths_outside_the_project() {
        let (dir, tools) = project();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret.txt"), "x").unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();

        for path in [
            "../",
            "data/../../",
            outside.path().join("secret.txt").to_str().unwrap(),
            "link/secret.txt",
            "\\u{2e}\\u{2e}/",
        ] {
            let error = call(&tools, "read_file", path).unwrap_err();
            assert!(error.contains("outside the project"), "{path}: {error}");
        }
    }

    #[test]
    fn refuses_what_the_watcher_skips() {
        let (_dir, tools) = project();
        for path in [
            ".fair-witness/credentials.toml",
            "data/../.fair-witness/credentials.toml",
            ".fair-witnes\\u{73}/credentials.toml",
            "data/.fair-witness/credentials.toml",
            "data/.fair-witness",
            ".git/config",
            "scratch/tmp.csv",
            "data/.a.csv.swp",
            "data/.ipynb_checkpoints/a-checkpoint.csv",
        ] {
            for tool in ["read_file", "list_dir"] {
                assert_eq!(
                    call(&tools, tool, path),
                    Err(format!("{path} is not part of the research data")),
                    "{tool}"
                );
            }
        }
    }

    #[test]
    fn answers_for_a_hidden_path_as_for_one_that_is_not_there() {
        let (dir, _) = project();
        let root = dir.path();
        fs::create_dir(root.join("dmp")).unwrap();
        fs::write(root.join("dmp/final.json"), "{}").unwrap();
        fs::write(root.join("data/DMP.md"), "The plan").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("../dmp/final.json", root.join("data/plan.json")).unwrap();
        let hidden = HiddenPaths::new(vec!["/dmp/".to_string(), "DMP.md".to_string()]).unwrap();
        let tools =
            Tools::new(root, Filter::new(root).unwrap().hiding(hidden), Vec::new()).unwrap();
        let missing = |path: &str| {
            call(&tools, "read_file", path)
                .unwrap_err()
                .replace(path, "")
        };

        assert_eq!(missing("dmp/missing.json"), missing("data/missing.csv"));
        for path in [
            "dmp",
            "dmp/final.json",
            "data/DMP.md",
            "data/../dmp/final.json",
        ] {
            for tool in ["read_file", "list_dir"] {
                assert_eq!(
                    call(&tools, tool, path).unwrap_err().replace(path, ""),
                    missing("data/missing.csv"),
                    "{tool} {path}"
                );
            }
        }
        #[cfg(unix)]
        assert_eq!(missing("data/plan.json"), missing("data/missing.csv"));
        assert_eq!(call(&tools, "list_dir", ".").unwrap(), "data/");
        assert!(!call(&tools, "list_dir", "data").unwrap().contains("DMP"));
    }

    #[test]
    fn no_ignore_rule_opens_the_read_boundary() {
        let (dir, _) = project();
        let root = dir.path();
        fs::write(
            root.join(".fair-witness/ignore"),
            "!.fair-witness\n!.fair-witness/\n!.fair-witness/**\n!**/.fair-witness/**\n\
             !.git\n!.git/\n!.git/**\n!*\n!**\n",
        )
        .unwrap();
        let tools = Tools::new(root, Filter::new(root).unwrap(), Vec::new()).unwrap();

        for path in [
            ".fair-witness",
            ".fair-witness/credentials.toml",
            "data/.fair-witness/credentials.toml",
            ".git",
            ".git/config",
        ] {
            for tool in ["read_file", "list_dir"] {
                assert_eq!(
                    call(&tools, tool, path),
                    Err(format!("{path} is not part of the research data")),
                    "{tool}"
                );
            }
        }
        // The rules did take effect on what is noise.
        assert_eq!(
            call(&tools, "read_file", "scratch/tmp.csv").unwrap(),
            "id\n"
        );
        assert_eq!(
            call(&tools, "read_file", "data/.a.csv.swp").unwrap(),
            "id\n"
        );
        assert_eq!(call(&tools, "list_dir", ".").unwrap(), "data/\nscratch/");
    }

    #[test]
    #[cfg(unix)]
    fn refuses_a_link_to_or_named_as_what_the_watcher_skips() {
        let (dir, tools) = project();
        fs::create_dir(dir.path().join("notes")).unwrap();
        for (target, link) in [
            ("../.git/config", "data/remote"),
            ("data/a.csv", "private.csv"),
            ("../data", "notes/.fair-witness"),
        ] {
            std::os::unix::fs::symlink(target, dir.path().join(link)).unwrap();
        }

        for path in ["data/remote", "private.csv", "notes/.fair-witness/a.csv"] {
            assert_eq!(
                call(&tools, "read_file", path),
                Err(format!("{path} is not part of the research data"))
            );
        }
        assert_eq!(call(&tools, "list_dir", ".").unwrap(), "data/\nnotes/");
        assert_eq!(call(&tools, "list_dir", "notes").unwrap(), "(empty folder)");
    }

    #[test]
    fn reads_names_only_as_they_are_spelled() {
        let (_dir, tools) = project();
        // A file system that ignores case, as macOS and Windows do by default, finds
        // `.fair-witness/` and `.git/` under these names, which the filter does not know.
        for path in [
            ".FAIR-WITNESS/credentials.toml",
            ".Git/config",
            "DATA/A.CSV",
        ] {
            for tool in ["read_file", "list_dir"] {
                assert!(call(&tools, tool, path).is_err(), "{tool} {path}");
            }
        }
    }

    #[test]
    #[cfg(unix)]
    fn judges_a_path_through_a_link_by_its_name_and_where_it_leads() {
        use std::os::unix::fs::symlink;

        let (dir, _) = project();
        let root = dir.path();
        fs::write(
            root.join(".fair-witness/ignore"),
            "results/a.csv\nnotes/a.csv\n",
        )
        .unwrap();
        fs::write(root.join("data/b.csv"), "id\n").unwrap();
        fs::create_dir_all(root.join("data/raw")).unwrap();
        fs::create_dir(root.join("notes")).unwrap();
        symlink("data", root.join("results")).unwrap();
        symlink("../data/raw", root.join("notes/raw")).unwrap();
        let tools = Tools::new(root, Filter::new(root).unwrap(), Vec::new()).unwrap();

        // The rule for the name holds in the folder the link leads to as for the file.
        assert_eq!(
            call(&tools, "read_file", "results/a.csv"),
            Err("results/a.csv is not part of the research data".to_string())
        );
        assert_eq!(
            call(&tools, "list_dir", "results").unwrap(),
            "b.csv (3 bytes)\nraw/"
        );
        // `..` leaves the folder the link leads to, `data/raw/`, as the system does, so this is
        // `data/a.csv` and not `notes/a.csv`.
        assert_eq!(
            call(&tools, "read_file", "notes/raw/../a.csv").unwrap(),
            "id,name\n1,x\n"
        );
    }

    #[test]
    #[cfg(unix)]
    fn stops_at_a_loop_of_links() {
        let (dir, tools) = project();
        std::os::unix::fs::symlink("loop", dir.path().join("loop")).unwrap();
        assert_eq!(
            call(&tools, "read_file", "loop"),
            Err("loop: too many links".to_string())
        );
    }

    #[test]
    #[cfg(unix)]
    fn refuses_a_pipe_without_waiting_for_a_writer() {
        let (dir, tools) = project();
        let stream = dir.path().join("data/stream");
        let status = std::process::Command::new("mkfifo")
            .arg(&stream)
            .status()
            .unwrap();
        assert!(status.success());

        assert_eq!(
            call(&tools, "list_dir", "data").unwrap(),
            "a.csv (12 bytes)\nstream (not a regular file)"
        );
        let (sender, receiver) = std::sync::mpsc::channel();
        let filter = Filter::new(dir.path()).unwrap();
        let root = stream.clone();
        std::thread::spawn(move || {
            let read = call(&tools, "read_file", "data/stream");
            // As if a pipe had taken the project folder's place.
            let made = Tools::new(&root, filter, Vec::new())
                .map(|_| ())
                .map_err(|e| e.to_string());
            sender.send((read, made))
        });
        let (read, made) = receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        assert_eq!(
            read,
            Err("data/stream is not a regular file, such as a pipe or a device".to_string())
        );
        let canonical = crate::canonicalize(&stream).unwrap();
        assert_eq!(made, Err(format!("could not open {}", canonical.display())));
    }

    #[test]
    #[cfg(unix)]
    fn keeps_to_what_it_checked_when_links_take_its_place() {
        use std::os::unix::fs::symlink;

        let (dir, tools) = project();
        let root = dir.path();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret.txt"), "secret").unwrap();
        let file = tools.find("data/a.csv").unwrap();
        let folder = tools.find("data").unwrap();

        // Between the check and the read, another process puts a link out of the project in
        // the file's place, then a link into `.fair-witness/` in its folder's.
        fs::rename(root.join("data/a.csv"), root.join("data/b.csv")).unwrap();
        symlink(outside.path().join("secret.txt"), root.join("data/a.csv")).unwrap();
        fs::rename(root.join("data"), root.join("old")).unwrap();
        symlink(".fair-witness", root.join("data")).unwrap();

        assert_eq!(
            read_file("data/a.csv", file.entry).unwrap().text,
            "id,name\n1,x\n"
        );
        let link_size = outside.path().join("secret.txt").as_os_str().len();
        assert_eq!(
            tools.list_dir("data", folder, 0).unwrap(),
            format!("a.csv ({link_size} bytes)\nb.csv (12 bytes)")
        );
    }

    #[test]
    #[cfg(unix)]
    fn stops_when_the_project_folder_is_replaced() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("project");
        let tools = project_in(&root);
        fs::rename(&root, parent.path().join("saved")).unwrap();

        let replaced = Err(
            "data/a.csv: the project folder was moved or replaced since the review started"
                .to_string(),
        );
        std::os::unix::fs::symlink("saved/.fair-witness", &root).unwrap();
        assert_eq!(call(&tools, "read_file", "data/a.csv"), replaced);
        fs::remove_file(&root).unwrap();
        // An empty folder in its place has no cache tags, which the filter looks for by path.
        fs::create_dir(&root).unwrap();
        assert_eq!(call(&tools, "read_file", "data/a.csv"), replaced);
    }

    #[test]
    #[cfg(unix)]
    fn reads_a_file_by_the_name_list_dir_shows() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let (dir, tools) = project();
        fs::write(dir.path().join("data/two\nlines.csv"), "id\n2\n").unwrap();
        fs::write(dir.path().join("data/back\\n.csv"), "id\n3\n").unwrap();
        let latin1 = OsStr::from_bytes(b"latin1-\xe9t\xe9.csv");
        fs::write(dir.path().join("data").join(latin1), "id\n4\n").unwrap();

        assert_eq!(
            call(&tools, "list_dir", "data").unwrap(),
            "a.csv (12 bytes)\nback\\\\n.csv (5 bytes)\nlatin1-\\xe9t\\xe9.csv (5 bytes)\n\
             two\\nlines.csv (5 bytes)"
        );
        assert_eq!(
            call(&tools, "read_file", "data/latin1-\\xe9t\\xe9.csv").unwrap(),
            "id\n4\n"
        );
        assert_eq!(
            call(&tools, "read_file", "data/two\\nlines.csv").unwrap(),
            "id\n2\n"
        );
        assert_eq!(
            call(&tools, "read_file", "data/two\nlines.csv").unwrap(),
            "id\n2\n"
        );
        assert_eq!(
            call(&tools, "read_file", "data/back\\\\n.csv").unwrap(),
            "id\n3\n"
        );
    }

    #[test]
    fn describes_binary_files_instead_of_dumping_them() {
        let (dir, tools) = project();
        fs::write(
            dir.path().join("scan.bin"),
            b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR",
        )
        .unwrap();
        assert_eq!(
            call(&tools, "read_file", "scan.bin").unwrap(),
            "binary file, 16 bytes; starts with: 89 50 4e 47 0d 0a 1a 0a 00 00 00 0d 49 48 44 52",
        );
    }
}
