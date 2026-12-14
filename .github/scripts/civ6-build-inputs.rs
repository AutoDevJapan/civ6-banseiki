use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

fn git_command(root: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(root)
        .arg("--no-replace-objects")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = git_command(root)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "Git {} failed while checking build inputs",
            args[0]
        ));
    }
    Ok(output.stdout)
}

fn git_text(root: &Path, args: &[&str]) -> Result<String, String> {
    String::from_utf8(git(root, args)?).map_err(|_| "Git output is not UTF-8".into())
}

fn is_oid(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

struct TrackedFile<'a> {
    name: &'a str,
    blob: &'a str,
    bytes: u64,
}

fn tracked_files(tree: &str) -> Result<Vec<TrackedFile<'_>>, String> {
    let records = tree
        .strip_suffix('\0')
        .ok_or("Git tree input inventory is empty or incomplete")?;
    records
        .split('\0')
        .map(|record| {
            let (attributes, name) = record.split_once('\t').ok_or("Invalid Git tree entry")?;
            let fields: Vec<_> = attributes.split_ascii_whitespace().collect();
            let ["100644" | "100755", "blob", blob, bytes] = fields.as_slice() else {
                return Err("Git tree contains a non-regular or unsupported build input".into());
            };
            let bytes = bytes.parse().map_err(|_| "Invalid Git blob size")?;
            if !is_oid(blob)
                || name.split('/').any(|part| {
                    part.is_empty()
                        || matches!(part, "." | "..")
                        || part.eq_ignore_ascii_case(".git")
                })
                || name
                    .chars()
                    .any(|c| c.is_control() || matches!(c, ':' | '\\' | '"'))
            {
                return Err("Git tree contains an invalid blob or relative input path".into());
            }
            Ok(TrackedFile { name, blob, bytes })
        })
        .collect()
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }
    #[cfg(not(windows))]
    {
        metadata.is_symlink()
    }
}

fn disk_name_matches(
    path: &Path,
    entries: &mut HashMap<PathBuf, HashSet<OsString>>,
) -> io::Result<bool> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing path parent"))?;
    let basename = path
        .file_name()
        .ok_or_else(|| io::Error::other("Missing path name"))?;
    if !entries.contains_key(parent) {
        let names = fs::read_dir(parent)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<HashSet<_>>>()?;
        entries.insert(parent.to_path_buf(), names);
    }
    Ok(entries[parent].contains(basename))
}

fn check_file_paths(root: &Path, files: &[TrackedFile<'_>]) -> Result<(), String> {
    let mut checked_dirs = HashSet::<PathBuf>::new();
    let mut directory_entries = HashMap::new();
    for file in files {
        let path = root.join(file.name);
        let directories: Vec<_> = path
            .ancestors()
            .skip(1)
            .take_while(|dir| *dir != root && !checked_dirs.contains(*dir))
            .collect();
        let invalid = || {
            format!(
                "Tracked input {} is missing or is not a regular checkout file",
                file.name
            )
        };
        let check_spelling = |entry: &Path, entries: &mut HashMap<PathBuf, HashSet<OsString>>| {
            if !disk_name_matches(entry, entries).map_err(|_| invalid())? {
                return Err(format!(
                    "Tracked input {} differs from its recorded path spelling",
                    file.name
                ));
            }
            Ok(())
        };
        for dir in directories.into_iter().rev() {
            let metadata = fs::symlink_metadata(dir).map_err(|_| invalid())?;
            if is_link(&metadata) || !metadata.is_dir() {
                return Err(invalid());
            }
            check_spelling(dir, &mut directory_entries)?;
            checked_dirs.insert(dir.to_path_buf());
        }
        let metadata = fs::symlink_metadata(&path).map_err(|_| invalid())?;
        if is_link(&metadata) || !metadata.is_file() {
            return Err(invalid());
        }
        check_spelling(&path, &mut directory_entries)?;
        if metadata.len() != file.bytes {
            return Err(format!(
                "Tracked input {} differs from its committed Git blob size",
                file.name
            ));
        }
    }
    Ok(())
}

fn worktree_blobs(root: &Path, files: &[TrackedFile<'_>]) -> Result<String, String> {
    let mut paths = String::new();
    for file in files {
        paths.push_str(file.name);
        paths.push('\n');
    }
    let mut child = git_command(root)
        .args(["hash-object", "--no-filters", "--stdin-paths"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut stdin = child
        .stdin
        .take()
        .expect("Git stdin was configured as a pipe");
    let output = std::thread::scope(|scope| -> io::Result<Output> {
        let writer = scope.spawn(move || stdin.write_all(paths.as_bytes()));
        let output = child.wait_with_output();
        let written = writer.join().expect("Git input writer panicked");
        let output = output?;
        if output.status.success() {
            written?;
        }
        Ok(output)
    })
    .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err("Git could not hash the checkout input bytes".into());
    }
    String::from_utf8(output.stdout).map_err(|_| "Git input hashes are not UTF-8".into())
}

fn checked_snapshot(root: &Path, expected: &str) -> Result<(Vec<u8>, usize), String> {
    if !is_oid(expected) || git_text(root, &["rev-parse", "--verify", "HEAD"])?.trim() != expected {
        return Err("Expected commit differs from the checked-out commit".into());
    }
    if !git_text(root, &["rev-parse", "--show-prefix"])?
        .trim()
        .is_empty()
    {
        return Err("Run the input check from the checkout root".into());
    }
    let staged = git_command(root)
        .args([
            "diff",
            "--cached",
            "--quiet",
            "--no-ext-diff",
            expected,
            "--",
        ])
        .status()
        .map_err(|e| e.to_string())?;
    match staged.code() {
        Some(0) => {}
        Some(1) => return Err("Staged files differ from the expected commit".into()),
        _ => return Err("Git could not verify the staged inputs".into()),
    }
    // Cargo discovers workspace members, build scripts, and Rust targets. The autotest build script scans JAC MOD metadata.
    let untracked = git(
        root,
        &[
            "ls-files",
            "--others",
            "-z",
            "--",
            ":(icase,glob)tools/civ6-*-rs/Cargo.toml",
            ":(icase,glob)tools/civ6-*-rs/build.rs",
            ":(icase,glob)tools/civ6-*-rs/src/**/*.rs",
            ":(icase,glob)poc/**/JAC_*.modinfo",
            ":(icase).cargo/config",
            ":(icase).cargo/config.toml",
        ],
    )?;
    if !untracked.is_empty() {
        return Err(
            "Untracked workspace source, Cargo config or MOD metadata input was found".into(),
        );
    }

    let tree = git_text(
        root,
        &["rev-parse", "--verify", &format!("{expected}^{{tree}}")],
    )?;
    let tree = tree.trim();
    if !is_oid(tree) {
        return Err("Git tree identity is unavailable".into());
    }
    let records = git_text(root, &["ls-tree", "-r", "-l", "-z", "--full-tree", tree])?;
    let files = tracked_files(&records)?;
    check_file_paths(root, &files)?;
    let hashes = worktree_blobs(root, &files)?;
    let mut actual = hashes.lines();
    for file in &files {
        if actual.next() != Some(file.blob) {
            return Err(format!(
                "Tracked input {} differs from its committed Git blob",
                file.name
            ));
        }
    }
    if actual.next().is_some() {
        return Err("Git reported extra input hashes".into());
    }
    if git_text(root, &["rev-parse", "--verify", "HEAD"])?.trim() != expected {
        return Err("The checked-out commit changed while reading the build inputs".into());
    }
    // The Git tree records are root-relative, ordered by Git, and NUL-delimited.
    let mut snapshot = format!("civ6-git-build-inputs/v1\n{expected}\n{tree}\n").into_bytes();
    snapshot.extend_from_slice(records.as_bytes());
    Ok((snapshot, files.len()))
}

pub(crate) fn capture(root: &Path, expected: &str, inventory: &Path) -> Result<usize, String> {
    let (snapshot, count) = checked_snapshot(root, expected)?;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(inventory)
        .and_then(|mut file| file.write_all(&snapshot))
        .map_err(|_| "Could not create the pre-build input inventory")?;
    Ok(count)
}

pub(crate) fn verify(root: &Path, expected: &str, inventory: &Path) -> Result<usize, String> {
    use std::io::Read;

    let (snapshot, count) = checked_snapshot(root, expected)?;
    let file =
        fs::File::open(inventory).map_err(|_| "Could not read the pre-build input inventory")?;
    let mut before = Vec::new();
    file.take(snapshot.len() as u64 + 1)
        .read_to_end(&mut before)
        .map_err(|_| "Could not read the pre-build input inventory")?;
    if before != snapshot {
        return Err("The build input inventory differs from the pre-build inventory".into());
    }
    Ok(count)
}

#[cfg(not(test))]
fn run() -> Result<usize, String> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [phase, expected, inventory] = args.as_slice() else {
        return Err("Usage: civ6-build-inputs <capture|verify> <commit> <inventory-path>".into());
    };
    let root = std::env::current_dir().map_err(|e| e.to_string())?;
    let expected = expected.to_str().ok_or("Expected commit is not UTF-8")?;
    let inventory = Path::new(inventory);
    match phase.to_str() {
        Some("capture") => capture(&root, expected, inventory),
        Some("verify") => verify(&root, expected, inventory),
        _ => Err("Expected capture or verify".into()),
    }
}

#[cfg(not(test))]
fn main() -> std::process::ExitCode {
    match run() {
        Ok(count) => {
            println!("{count}");
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}
