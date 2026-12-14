#[path = "../../../.github/scripts/civ6-build-inputs.rs"]
mod inputs;

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

const TRACKED: &str = "tools/civ6-demo-rs/src/bin/入力 file.rs";

const TRACKED_MOD: &str = "poc/project/JAC_Fixture.modinfo";

fn git(root: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    command.current_dir(root).args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Git command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

struct Fixture {
    temp: tempfile::TempDir,
    repo: PathBuf,
    inventory: PathBuf,
    head: String,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("fixture with spaces");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "--object-format=sha1"]);
        git(&repo, &["config", "core.autocrlf", "false"]);
        let mut f = Self {
            inventory: temp.path().join("input inventory"),
            temp,
            repo,
            head: String::new(),
        };
        f.write(".gitignore", b"tools/target/\npoc/**/*.modinfo\n.cargo/\n");
        f.write(TRACKED, b"first\n");
        f.write(TRACKED_MOD, b"");
        git(&f.repo, &["add", "--all"]);
        git(&f.repo, &["add", "--force", "--", TRACKED_MOD]);
        let no_hooks = f.temp.path().join("empty-hooks");
        fs::create_dir(&no_hooks).unwrap();
        let config = format!("core.hooksPath={}", no_hooks.display());
        git(
            &f.repo,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                &config,
                "commit",
                "-qm",
                "fixture",
            ],
        );
        f.head = git(&f.repo, &["rev-parse", "--verify", "HEAD"])
            .trim()
            .to_owned();
        f
    }

    fn write(&self, relative: &str, bytes: &[u8]) {
        let path = self.repo.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn capture(&self) -> Result<usize, String> {
        inputs::capture(&self.repo, &self.head, &self.inventory)
    }

    fn verify(&self) -> Result<usize, String> {
        inputs::verify(&self.repo, &self.head, &self.inventory)
    }
}

#[test]
fn preserves_the_committed_relative_inventory_and_ignores_build_outputs() {
    let f = Fixture::new();
    assert_eq!(f.capture().unwrap(), 3);
    f.write("tools/target/release/civ6-autotest.exe", b"fixture");
    assert_eq!(f.verify().unwrap(), 3);
    let inventory = fs::read(&f.inventory).unwrap();
    let inventory = std::str::from_utf8(&inventory).unwrap();
    assert!(inventory.contains(&format!("\t{TRACKED}\0")));
    assert!(!inventory.contains(f.temp.path().to_str().unwrap()));
    let replay = f.temp.path().join("second inventory");
    assert_eq!(inputs::capture(&f.repo, &f.head, &replay).unwrap(), 3);
    assert_eq!(fs::read(replay).unwrap(), inventory.as_bytes());
}

#[test]
fn notices_equal_size_changes_on_a_path_git_status_ignores() {
    let f = Fixture::new();
    f.capture().unwrap();
    git(
        &f.repo,
        &["update-index", "--assume-unchanged", "--", TRACKED],
    );
    f.write(TRACKED, b"other\n");
    assert!(git(&f.repo, &["status", "--porcelain"]).is_empty());
    assert!(f
        .verify()
        .unwrap_err()
        .contains("differs from its committed Git blob"));
}

#[test]
fn detects_deletion_and_an_index_change() {
    let f = Fixture::new();
    f.capture().unwrap();
    let tracked = f.repo.join(TRACKED);
    fs::remove_file(&tracked).unwrap();
    assert!(f
        .verify()
        .unwrap_err()
        .contains("missing or is not a regular checkout file"));
    f.write(TRACKED, b"first\n");
    git(&f.repo, &["rm", "--cached", "-q", "--", TRACKED]);
    assert_eq!(
        f.verify().unwrap_err(),
        "Staged files differ from the expected commit"
    );
}

#[test]
fn detects_files_discovered_by_the_build_even_if_git_ignores_them() {
    for path in [
        "poc/project/deeper/JAC_Added.modinfo",
        "tools/civ6-added-rs/Cargo.toml",
        "tools/civ6-demo-rs/src/bin/added/main.rs",
        "tools/civ6-demo-rs/build.rs",
        ".cargo/config.toml",
    ] {
        let f = Fixture::new();
        f.capture().unwrap();
        f.write(path, b"added\n");
        assert!(f.verify().unwrap_err().contains("Untracked"), "{path}");
    }
}

#[test]
fn rejects_the_wrong_commit_and_a_changed_or_missing_capture() {
    let f = Fixture::new();
    assert!(inputs::capture(&f.repo, &"0".repeat(40), &f.inventory)
        .unwrap_err()
        .contains("Expected commit differs"));
    assert_eq!(
        f.verify().unwrap_err(),
        "Could not read the pre-build input inventory"
    );
    f.capture().unwrap();
    assert_eq!(
        f.capture().unwrap_err(),
        "Could not create the pre-build input inventory"
    );
    fs::OpenOptions::new()
        .append(true)
        .open(&f.inventory)
        .unwrap()
        .write_all(b"trailing")
        .unwrap();
    assert_eq!(
        f.verify().unwrap_err(),
        "The build input inventory differs from the pre-build inventory"
    );
}

#[test]
fn detects_case_variants_of_untracked_windows_build_inputs() {
    let f = Fixture::new();
    f.capture().unwrap();
    f.write("tools/civ6-demo-rs/Build.rs", b"// fixture\n");
    assert!(f.verify().unwrap_err().contains("Untracked"));
}

#[cfg(windows)]
#[test]
fn rejects_case_changes_to_tracked_mod_metadata() {
    let f = Fixture::new();
    git(&f.repo, &["config", "core.ignorecase", "true"]);
    f.capture().unwrap();
    let original = f.repo.join(TRACKED_MOD);
    let intermediate = f.repo.join("poc/project/rename-fixture.tmp");
    let different_case = f.repo.join("poc/project/jac_fixture.modinfo");
    fs::rename(original, &intermediate).unwrap();
    fs::rename(intermediate, different_case).unwrap();
    let error = f.verify().unwrap_err();
    assert!(error.contains("recorded path spelling"), "{error}");
}
