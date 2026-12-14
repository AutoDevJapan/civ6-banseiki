use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::Path,
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{read_file, verify_pe_role, ImageRole, MAX_IMAGE_BYTES};

const PRODUCT_TARGETS: [&str; 3] = [
    "civ6-autotest",
    "civ6-startup-diagnostics",
    "civ6-bootstrap-scene",
];
const PACKAGE_DIR: &str = "tools/civ6-autotest-rs";

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct ReleaseEvidence {
    cargo_stdout_sha256: String,
    artifacts: Vec<ExecutableEvidence>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct ExecutableEvidence {
    target: String,
    file: String,
    bytes: usize,
    sha256: String,
    opt_level: String,
    fresh: bool,
}

impl ReleaseEvidence {
    fn verify_against(&self, expected: &Self) -> Result<(), String> {
        if self.cargo_stdout_sha256 != expected.cargo_stdout_sha256 {
            return Err("Cargo stdout differs from the release build receipt".into());
        }
        if self.artifacts.len() != expected.artifacts.len() {
            return Err("Product list differs from the release build receipt".into());
        }
        for (actual, expected) in self.artifacts.iter().zip(&expected.artifacts) {
            if actual != expected {
                return Err(format!(
                    "{} differs from the release build receipt",
                    actual.file
                ));
            }
        }
        Ok(())
    }
}

pub(super) fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) fn read_receipt(bytes: &[u8], expected_sha256: &str) -> Result<ReleaseEvidence, String> {
    if sha256(bytes) != expected_sha256 {
        return Err("Release build receipt digest differs".into());
    }
    serde_json::from_slice(bytes).map_err(|_| "Invalid release build receipt".into())
}

#[derive(Debug)]
struct InspectedExecutable {
    evidence: ExecutableEvidence,
    image: Vec<u8>,
}

#[derive(Debug)]
pub(super) struct InspectedRelease {
    cargo_stdout_sha256: String,
    artifacts: Vec<InspectedExecutable>,
}

impl InspectedRelease {
    pub(super) fn evidence(&self) -> ReleaseEvidence {
        ReleaseEvidence {
            cargo_stdout_sha256: self.cargo_stdout_sha256.clone(),
            artifacts: self
                .artifacts
                .iter()
                .map(|item| item.evidence.clone())
                .collect(),
        }
    }

    pub(super) fn verify_and_stage(
        &self,
        expected: &ReleaseEvidence,
        package_input_dir: Option<&Path>,
    ) -> Result<ReleaseEvidence, String> {
        let evidence = self.evidence();
        evidence.verify_against(expected)?;
        if let Some(directory) = package_input_dir {
            fs::create_dir(directory).map_err(|error| {
                format!("Could not create the verified package input directory: {error}")
            })?;
            for item in &self.artifacts {
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(directory.join(&item.evidence.file))
                    .and_then(|mut file| file.write_all(&item.image))
                    .map_err(|error| {
                        format!(
                            "{}: could not save verified bytes: {error}",
                            item.evidence.file
                        )
                    })?;
            }
        }
        Ok(evidence)
    }
}

/// Return the package candidates and their retained, verified image bytes.
pub(super) fn read_package_inputs(
    directory: &Path,
    expected: &ReleaseEvidence,
) -> Result<InspectedRelease, String> {
    if expected.artifacts.len() != PRODUCT_TARGETS.len() {
        return Err("Release build receipt does not contain all product executables".into());
    }
    let artifacts = PRODUCT_TARGETS
        .into_iter()
        .zip(&expected.artifacts)
        .map(|(target, evidence)| {
            let file = format!("{target}.exe");
            if evidence.target != target || evidence.file != file {
                return Err("Release build receipt contains an unexpected executable".into());
            }
            if !has_exact_name(directory, &file)
                .map_err(|error| format!("{file}: could not list package inputs: {error}"))?
            {
                return Err(format!("{file}: verified package input is missing"));
            }
            let path = directory.join(&file);
            let metadata = fs::symlink_metadata(&path).map_err(|error| {
                format!("{file}: could not locate verified package input: {error}")
            })?;
            if !metadata.is_file() {
                return Err(format!(
                    "{file}: verified package input is not a regular file"
                ));
            }
            let image = read_file(&path, MAX_IMAGE_BYTES).map_err(|error| {
                format!("{file}: could not read verified package input: {error}")
            })?;
            if image.len() != evidence.bytes || sha256(&image) != evidence.sha256 {
                return Err(format!(
                    "{file}: package input differs from the verified release bytes"
                ));
            }
            Ok(InspectedExecutable {
                evidence: evidence.clone(),
                image,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(InspectedRelease {
        cargo_stdout_sha256: expected.cargo_stdout_sha256.clone(),
        artifacts,
    })
}

fn has_exact_name(directory: &Path, name: &str) -> io::Result<bool> {
    for entry in fs::read_dir(directory)? {
        if entry?.file_name() == name {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn inspect(
    workspace: &Path,
    release_dir: &Path,
    cargo_log: &[u8],
) -> Result<InspectedRelease, String> {
    let messages = std::str::from_utf8(cargo_log).map_err(|_| "Cargo output is not UTF-8")?;
    let mut selected = PRODUCT_TARGETS.map(|_| None);
    let mut finished = false;
    for line in messages
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if finished {
            return Err("data follows Cargo build completion".into());
        }
        // Some tools can write ordinary stdout even in Cargo's JSON mode.
        if !line.starts_with('{') {
            continue;
        }
        let record: Value = serde_json::from_str(line).map_err(|_| "invalid Cargo JSON message")?;
        match record["reason"].as_str() {
            Some("build-finished") => {
                if record["success"] != true {
                    return Err("Cargo build did not finish successfully".into());
                }
                finished = true;
            }
            Some("compiler-artifact") => {
                if let Some(index) = PRODUCT_TARGETS
                    .iter()
                    .position(|name| record["target"]["name"] == *name)
                {
                    if selected[index].replace(record).is_some() {
                        return Err(format!(
                            "{}.exe: duplicate Cargo artifact record",
                            PRODUCT_TARGETS[index]
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    if !finished {
        return Err("Cargo build completion is missing".into());
    }

    let records = PRODUCT_TARGETS
        .into_iter()
        .zip(selected)
        .map(|(target, record)| {
            record
                .map(|record| (target, record))
                .ok_or_else(|| format!("{target}.exe: missing Cargo artifact record"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let package_id = records[0].1["package_id"]
        .as_str()
        .filter(|id| !id.is_empty());
    if package_id.is_none()
        || records
            .iter()
            .any(|(_, record)| record["package_id"].as_str() != package_id)
    {
        return Err("Cargo records disagree on the product package identity".into());
    }

    let package_dir = workspace.join(PACKAGE_DIR);
    let canonical_release = release_dir
        .canonicalize()
        .map_err(|error| format!("could not locate the release directory: {error}"))?;
    let artifacts = records
        .into_iter()
        .map(|(target, record)| {
            inspect_executable(
                &record,
                target,
                &package_dir,
                release_dir,
                &canonical_release,
            )
            .map_err(|error| format!("{target}.exe: {error}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(InspectedRelease {
        cargo_stdout_sha256: sha256(cargo_log),
        artifacts,
    })
}

fn matches_path(value: &Value, expected: &Path, canonical: &Path) -> bool {
    value
        .as_str()
        .map(Path::new)
        .is_some_and(|path| path.is_absolute() && (path == expected || path == canonical))
}

fn inspect_executable(
    record: &Value,
    target: &'static str,
    package_dir: &Path,
    release_dir: &Path,
    canonical_release: &Path,
) -> Result<InspectedExecutable, String> {
    let manifest = package_dir.join("Cargo.toml");
    let canonical_manifest = manifest
        .canonicalize()
        .map_err(|error| format!("could not locate the product Cargo manifest: {error}"))?;
    if !matches_path(&record["manifest_path"], &manifest, &canonical_manifest) {
        return Err("Cargo manifest path differs from this checkout".into());
    }
    let source = package_dir.join(format!("src/bin/{target}.rs"));
    let canonical_source = source
        .canonicalize()
        .map_err(|error| format!("could not locate the target source: {error}"))?;
    if !matches_path(&record["target"]["src_path"], &source, &canonical_source) {
        return Err("Cargo target source path differs from this checkout".into());
    }

    let profile = &record["profile"];
    if record["target"]["kind"] != json!(["bin"])
        || record["target"]["crate_types"] != json!(["bin"])
        || profile["test"] != false
    {
        return Err("Cargo target is not a release binary".into());
    }
    let opt_level = profile["opt_level"]
        .as_str()
        .filter(|level| matches!(*level, "0" | "1" | "2" | "3" | "s" | "z"))
        .ok_or("Cargo optimization level is missing or invalid")?;
    let fresh = record["fresh"]
        .as_bool()
        .ok_or("Cargo freshness flag is missing")?;

    let file = format!("{target}.exe");
    if !has_exact_name(release_dir, &file)
        .map_err(|error| format!("could not list release directory: {error}"))?
    {
        return Err("Cargo executable is absent with the recorded file name".into());
    }
    let expected = release_dir.join(&file);
    let canonical = expected
        .canonicalize()
        .map_err(|error| format!("could not locate the reported executable: {error}"))?;
    if canonical != canonical_release.join(&file)
        || !matches_path(&record["executable"], &expected, &canonical)
    {
        return Err("Cargo executable path differs from the expected release file".into());
    }

    let filenames = record["filenames"]
        .as_array()
        .ok_or("Cargo filenames are missing")?;
    let mut executables = filenames.iter().filter(|value| {
        value.as_str().is_some_and(|name| {
            Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        })
    });
    if filenames.iter().any(|value| !value.is_string())
        || !executables
            .next()
            .is_some_and(|path| matches_path(path, &expected, &canonical))
        || executables.next().is_some()
    {
        return Err("Cargo filenames must identify exactly the expected executable".into());
    }

    let image = read_file(&expected, MAX_IMAGE_BYTES)
        .map_err(|error| format!("could not read PE: {error}"))?;
    verify_pe_role(&image, ImageRole::Exe)?;
    Ok(InspectedExecutable {
        evidence: ExecutableEvidence {
            target: target.to_owned(),
            file,
            bytes: image.len(),
            sha256: sha256(&image),
            opt_level: opt_level.to_owned(),
            fresh,
        },
        image,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};

    const FIRST: &str = "civ6-autotest";
    const SECOND: &str = "civ6-startup-diagnostics";
    const SCENE: &str = "civ6-bootstrap-scene";

    struct Fixture {
        workspace: tempfile::TempDir,
        release_dir: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let workspace = tempfile::tempdir().unwrap();
            let package = workspace.path().join(PACKAGE_DIR);
            let release_dir = workspace.path().join("tools/target/release");
            fs::create_dir_all(package.join("src/bin")).unwrap();
            fs::create_dir_all(&release_dir).unwrap();
            fs::write(package.join("Cargo.toml"), b"[package]\n").unwrap();
            for (target, marker) in [(FIRST, 1), (SECOND, 2), (SCENE, 3)] {
                fs::write(
                    package.join(format!("src/bin/{target}.rs")),
                    b"fn main() {}",
                )
                .unwrap();
                let mut exe = super::super::tests::image(super::super::ImageRole::Exe);
                exe[0x200] = marker;
                fs::write(release_dir.join(format!("{target}.exe")), exe).unwrap();
            }
            Self {
                workspace,
                release_dir,
            }
        }

        fn artifact(&self, target: &str) -> Value {
            let package = self.workspace.path().join(PACKAGE_DIR);
            let exe = self.release_dir.join(format!("{target}.exe"));
            json!({
                "reason": "compiler-artifact",
                "package_id": "fixture-package",
                "manifest_path": package.join("Cargo.toml"),
                "target": {
                    "name": target,
                    "src_path": package.join(format!("src/bin/{target}.rs")),
                    "kind": ["bin"],
                    "crate_types": ["bin"]
                },
                "profile": {"opt_level": "s", "test": false},
                "filenames": [self.release_dir.join(format!("{target}.pdb")), exe],
                "executable": exe,
                "fresh": target == FIRST
            })
        }

        fn completed_build(&self) -> [Value; 4] {
            [
                self.artifact(FIRST),
                self.artifact(SECOND),
                self.artifact(SCENE),
                finished(true),
            ]
        }

        fn log(&self, messages: &[Value]) -> Vec<u8> {
            let mut log = Vec::new();
            for message in messages {
                serde_json::to_writer(&mut log, message).unwrap();
                log.push(b'\n');
            }
            log
        }

        fn verify(&self, messages: &[Value]) -> Result<ReleaseEvidence, String> {
            inspect(
                self.workspace.path(),
                &self.release_dir,
                &self.log(messages),
            )
            .map(|result| result.evidence())
        }
    }

    fn finished(success: bool) -> Value {
        json!({"reason": "build-finished", "success": success})
    }

    #[test]
    fn chooses_expected_files_in_role_order_from_reordered_cargo_records() {
        let f = Fixture::new();
        let first = f.artifact(FIRST);
        let mut second = f.artifact(SECOND);
        second["filenames"].as_array_mut().unwrap().reverse();
        let third = f.artifact(SCENE);
        let report = f
            .verify(&[third.clone(), second.clone(), first.clone(), finished(true)])
            .unwrap();
        let reordered = f.verify(&[first, second, third, finished(true)]).unwrap();
        assert_eq!(report.artifacts, reordered.artifacts);
        assert_ne!(report.cargo_stdout_sha256, reordered.cargo_stdout_sha256);
        assert_eq!(
            report
                .artifacts
                .iter()
                .map(|artifact| artifact.target.as_str())
                .collect::<Vec<_>>(),
            [FIRST, SECOND, SCENE],
        );
        assert_ne!(report.artifacts[0].sha256, report.artifacts[1].sha256);
        assert_eq!(report.artifacts[0].opt_level, "s");
        assert!(report.artifacts[0].fresh);
        assert!(!report.artifacts[1].fresh);
    }

    #[test]
    fn rejects_swapping_two_real_exe_paths_between_targets() {
        let f = Fixture::new();
        let mut first = f.artifact(FIRST);
        let second = f.artifact(SECOND);
        first["executable"] = second["executable"].clone();
        first["filenames"] = second["filenames"].clone();
        let failure = f
            .verify(&[first, second, f.artifact(SCENE), finished(true)])
            .unwrap_err();
        assert!(
            failure.contains("civ6-autotest.exe: Cargo executable path differs"),
            "{failure}"
        );
    }

    #[test]
    fn rejects_wrong_manifest_source_or_crate_type() {
        let f = Fixture::new();
        let second = f.artifact(SECOND);
        let mut wrong_manifest = f.artifact(FIRST);
        wrong_manifest["manifest_path"] = second["target"]["src_path"].clone();
        let mut wrong_source = f.artifact(FIRST);
        wrong_source["target"]["src_path"] = second["target"]["src_path"].clone();
        let mut wrong_kind = f.artifact(FIRST);
        wrong_kind["target"]["crate_types"] = json!(["cdylib"]);
        for (first, reason) in [
            (wrong_manifest, "Cargo manifest path differs"),
            (wrong_source, "Cargo target source path differs"),
            (wrong_kind, "Cargo target is not a release binary"),
        ] {
            let failure = f
                .verify(&[first, second.clone(), f.artifact(SCENE), finished(true)])
                .unwrap_err();
            assert!(failure.contains(reason), "{failure}");
        }
    }

    #[test]
    fn requires_one_record_per_role_even_when_expected_files_are_present() {
        let f = Fixture::new();
        let first = f.artifact(FIRST);
        let second = f.artifact(SECOND);
        let scene = f.artifact(SCENE);
        let missing = f
            .verify(&[first.clone(), second.clone(), finished(true)])
            .unwrap_err();
        assert_eq!(
            missing,
            "civ6-bootstrap-scene.exe: missing Cargo artifact record"
        );
        let duplicated = f
            .verify(&[first, second, scene.clone(), scene, finished(true)])
            .unwrap_err();
        assert_eq!(
            duplicated,
            "civ6-bootstrap-scene.exe: duplicate Cargo artifact record"
        );
    }

    #[test]
    fn rejects_incomplete_or_failed_cargo_stream() {
        let f = Fixture::new();
        let first = f.artifact(FIRST);
        let second = f.artifact(SECOND);
        for (messages, reason) in [
            (
                vec![first.clone(), second.clone()],
                "Cargo build completion is missing",
            ),
            (
                vec![first.clone(), second.clone(), finished(false)],
                "Cargo build did not finish successfully",
            ),
            (
                vec![first, finished(true), second],
                "data follows Cargo build completion",
            ),
        ] {
            let failure = f.verify(&messages).unwrap_err();
            assert!(failure.contains(reason), "{failure}");
        }
    }

    #[test]
    fn compares_each_product_against_the_build_completion_receipt() {
        let f = Fixture::new();
        let messages = f.completed_build();
        let recorded = f.verify(&messages).unwrap();
        let bytes = serde_json::to_vec(&recorded).unwrap();
        let sha = sha256(&bytes);
        let expected = read_receipt(&bytes, &sha).unwrap();
        assert!(recorded.verify_against(&expected).is_ok());

        // A harmless fixture payload change keeps the role, size and Cargo
        // output fixed. Acceptance still depends on the recorded image bytes.
        let file = f.release_dir.join(format!("{FIRST}.exe"));
        let mut image = fs::read(&file).unwrap();
        image[0x200] ^= 1;
        fs::write(&file, image).unwrap();
        let candidate = f.verify(&messages).unwrap();
        assert_eq!(candidate.cargo_stdout_sha256, expected.cargo_stdout_sha256);
        let failure = candidate.verify_against(&expected).unwrap_err();
        assert!(failure.contains("civ6-autotest.exe differs"), "{failure}");
        assert!(read_receipt(&bytes, &"0".repeat(64)).is_err());
    }

    #[test]
    fn keeps_verified_package_bytes_and_rechecks_the_package_directory() {
        let f = Fixture::new();
        let log = f.log(&f.completed_build());
        let observed = inspect(f.workspace.path(), &f.release_dir, &log).unwrap();
        let expected = observed.evidence();
        let original = observed.artifacts[0].image.clone();

        // The inspected buffer belongs to the checked version, even if the
        // original path no longer contains those bytes.
        let other = super::super::tests::image(super::super::ImageRole::Dll);
        assert_eq!(original.len(), other.len());
        fs::write(f.release_dir.join(format!("{FIRST}.exe")), &other).unwrap();
        let destination = f.workspace.path().join("verified inputs");
        let verified = observed
            .verify_and_stage(&expected, Some(&destination))
            .unwrap();
        assert_eq!(verified, expected);
        assert_eq!(
            fs::read(destination.join(format!("{FIRST}.exe"))).unwrap(),
            original
        );

        let inputs = read_package_inputs(&destination, &expected).unwrap();
        assert_eq!(inputs.evidence(), expected);
        assert_eq!(inputs.artifacts[0].image, original);

        let unapproved = f.workspace.path().join("different inputs");
        fs::create_dir(&unapproved).unwrap();
        fs::write(unapproved.join(&expected.artifacts[0].file), other).unwrap();
        for item in &observed.artifacts[1..] {
            fs::write(unapproved.join(&item.evidence.file), &item.image).unwrap();
        }
        let failure = read_package_inputs(&unapproved, &expected).unwrap_err();
        assert!(failure.contains("package input differs"), "{failure}");
    }

    #[test]
    fn creates_no_package_input_directory_when_release_evidence_differs() {
        let f = Fixture::new();
        let log = f.log(&f.completed_build());
        let observed = inspect(f.workspace.path(), &f.release_dir, &log).unwrap();
        let mut expected = observed.evidence();
        expected.artifacts[0].sha256 = "0".repeat(64);
        let destination = f.workspace.path().join("unused package inputs");
        assert!(observed
            .verify_and_stage(&expected, Some(&destination))
            .is_err());
        assert!(!destination.exists());
    }

    #[test]
    fn stages_the_verified_bootstrap_scene_and_checks_the_staged_bytes() {
        let f = Fixture::new();
        let log = f.log(&[
            f.artifact(SCENE),
            f.artifact(SECOND),
            f.artifact(FIRST),
            finished(true),
        ]);
        let observed = inspect(f.workspace.path(), &f.release_dir, &log).unwrap();
        let expected = observed.evidence();
        let scene = expected
            .artifacts
            .iter()
            .find(|artifact| artifact.target == SCENE)
            .expect("the bootstrap scene must be in the verified release");

        let file = f.release_dir.join(&scene.file);
        let scene_image = fs::read(&file).unwrap();
        assert_eq!(scene.sha256, sha256(&scene_image));
        let destination = f.workspace.path().join("verified scene");
        observed
            .verify_and_stage(&expected, Some(&destination))
            .unwrap();
        let staged_scene = destination.join(&scene.file);
        assert_eq!(fs::read(&staged_scene).unwrap(), scene_image);
        assert_eq!(
            read_package_inputs(&destination, &expected)
                .unwrap()
                .evidence(),
            expected
        );

        let mut replacement = scene_image;
        replacement[0x200] ^= 1;
        fs::write(&staged_scene, replacement).unwrap();
        let failure = read_package_inputs(&destination, &expected).unwrap_err();
        assert_eq!(
            failure,
            "civ6-bootstrap-scene.exe: package input differs from the verified release bytes"
        );
    }

    #[test]
    fn rejects_dll_bytes_even_when_the_cargo_record_names_an_exe() {
        let f = Fixture::new();
        let dll = super::super::tests::image(super::super::ImageRole::Dll);
        fs::write(f.release_dir.join(format!("{FIRST}.exe")), dll).unwrap();
        let failure = f.verify(&f.completed_build()).unwrap_err();
        assert!(
            failure.contains("PE executable/DLL kind differs"),
            "{failure}"
        );
    }
}
