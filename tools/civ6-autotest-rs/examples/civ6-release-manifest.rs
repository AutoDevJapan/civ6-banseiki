//! Collect existing build, Cargo, and PE evidence in a Windows release manifest.

#[path = "civ6-release-manifest/bundle.rs"]
mod bundle;

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    process::ExitCode,
};

use civ6_autotest_rs::product_exports::{
    ExportKind, PeExport, BOOTSTRAP_DLL_NAME, BOOTSTRAP_EXPORTS, NATIVE_BRIDGE_DLL_NAME,
    NATIVE_BRIDGE_EXPORTS,
};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const SCHEMA: &str = "civ6-windows-release-manifest/v1";
const MAX_EVIDENCE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_PACKAGE_IMAGE_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ImageKind {
    Exe,
    Dll,
}

struct Product {
    package: &'static str,
    target: &'static str,
    file: &'static str,
    kind: ImageKind,
    exports: &'static [(&'static str, ExportKind)],
}

const PRODUCTS: [Product; 5] = [
    Product {
        package: "civ6-autotest-rs",
        target: "civ6-autotest",
        file: "civ6-autotest.exe",
        kind: ImageKind::Exe,
        exports: &[],
    },
    Product {
        package: "civ6-autotest-rs",
        target: "civ6-startup-diagnostics",
        file: "civ6-startup-diagnostics.exe",
        kind: ImageKind::Exe,
        exports: &[],
    },
    Product {
        package: "civ6-autotest-rs",
        target: "civ6-bootstrap-scene",
        file: "civ6-bootstrap-scene.exe",
        kind: ImageKind::Exe,
        exports: &[],
    },
    Product {
        package: "civ6-native-bridge-rs",
        target: "civ6_native_bridge_rs",
        file: NATIVE_BRIDGE_DLL_NAME,
        kind: ImageKind::Dll,
        exports: NATIVE_BRIDGE_EXPORTS,
    },
    Product {
        package: "civ6-bootstrap-rs",
        target: "civ6_bootstrap_rs",
        file: BOOTSTRAP_DLL_NAME,
        kind: ImageKind::Dll,
        exports: BOOTSTRAP_EXPORTS,
    },
];

#[derive(Clone, Debug, Serialize, Deserialize)]
struct BuildProof {
    source_sha: String,
    source_tree: String,
    source_file_count: usize,
    source_inventory_sha256: String,
    cargo_metadata_sha256: String,
    cargo_stdout_sha256: Vec<String>,
}

// These digests are inputs to compose, not part of the published manifest.
#[derive(Deserialize)]
struct ComposeProof {
    #[serde(flatten)]
    build: BuildProof,
    #[serde(default)]
    pe_verification_sha256: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ReleaseArtifact {
    target: String,
    file: String,
    bytes: u64,
    sha256: String,
    opt_level: String,
    fresh: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pe_exports: Vec<PeExport>,
}

#[derive(Deserialize)]
struct PeVerification {
    cargo_stdout_sha256: String,
    artifacts: Vec<ReleaseArtifact>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SelectedCargo {
    package: String,
    version: String,
    manifest_path: String,
    source_path: String,
    kind: Vec<String>,
    crate_types: Vec<String>,
    profile: CargoProfile,
    features: Vec<String>,
    cargo_stdout_sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CargoProfile {
    opt_level: String,
    debuginfo: Option<DebugInfo>,
    debug_assertions: bool,
    overflow_checks: bool,
    test: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum DebugInfo {
    Level(u32),
    Mode(DebugMode),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum DebugMode {
    LineTablesOnly,
    LineDirectivesOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MissingReason {
    CargoTargetMissing,
    CargoArtifactMissing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Coverage {
    Incomplete,
    AllRolesVerified,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Verification {
    Verified {
        release: ReleaseArtifact,
        cargo: SelectedCargo,
    },
    Missing {
        reason: MissingReason,
    },
    PeVerificationMissing {
        cargo: SelectedCargo,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct Artifact {
    file: String,
    target: String,
    kind: ImageKind,
    verification: Verification,
}

#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    schema: String,
    artifact_coverage: Coverage,
    build: BuildProof,
    artifacts: Vec<Artifact>,
    bundle: BundleEvidence,
}

#[derive(Debug, Serialize, Deserialize)]
struct BundleEvidence {
    expected_entries: usize,
    generation: BundleStatus,
    publication: BundleStatus,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum BundleStatus {
    NotEvaluated,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
struct Blocker<'a> {
    file: &'a str,
    reason: &'static str,
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Deserialize)]
struct CargoMetadata {
    version: u32,
    workspace_root: String,
    workspace_members: Vec<String>,
    packages: Vec<CargoPackage>,
}

#[derive(Deserialize)]
struct CargoPackage {
    id: String,
    name: String,
    version: String,
    manifest_path: String,
    targets: Vec<CargoTarget>,
}

#[derive(Deserialize, PartialEq, Eq)]
struct CargoTarget {
    name: String,
    kind: Vec<String>,
    crate_types: Vec<String>,
    src_path: String,
}

#[derive(Deserialize)]
struct CompilerArtifact {
    package_id: String,
    manifest_path: String,
    target: CargoTarget,
    profile: CargoProfile,
    features: Vec<String>,
    filenames: Vec<String>,
    executable: Option<String>,
    fresh: bool,
}

struct CargoOutput {
    digest: String,
    artifact: CompilerArtifact,
}

fn lowercase_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn validate_proof(proof: &BuildProof) -> Result<(), String> {
    if !lowercase_hex(&proof.source_sha, 40)
        || !lowercase_hex(&proof.source_tree, 40)
        || proof.source_file_count == 0
        || !lowercase_hex(&proof.source_inventory_sha256, 64)
        || !lowercase_hex(&proof.cargo_metadata_sha256, 64)
    {
        return Err("Invalid build input proof".into());
    }
    if proof.cargo_stdout_sha256.is_empty()
        || proof
            .cargo_stdout_sha256
            .iter()
            .any(|digest| !lowercase_hex(digest, 64))
        || proof
            .cargo_stdout_sha256
            .iter()
            .collect::<HashSet<_>>()
            .len()
            != proof.cargo_stdout_sha256.len()
    {
        return Err("Invalid Cargo output digests in the build proof".into());
    }
    Ok(())
}

fn source_files<'a>(proof: &BuildProof, inventory: &'a [u8]) -> Result<HashSet<&'a str>, String> {
    if sha256(inventory) != proof.source_inventory_sha256 {
        return Err("The source inventory digest differs from the build proof".into());
    }
    let text = std::str::from_utf8(inventory).map_err(|_| "The source inventory is not UTF-8")?;
    let mut parts = text.splitn(4, '\n');
    if parts.next() != Some("civ6-git-build-inputs/v1")
        || parts.next() != Some(&proof.source_sha)
        || parts.next() != Some(&proof.source_tree)
    {
        return Err("The source inventory commit or tree differs from the build proof".into());
    }
    let records = parts
        .next()
        .and_then(|body| body.strip_suffix('\0'))
        .ok_or("The source inventory has no complete file list")?;
    let mut files = HashSet::new();
    for record in records.split('\0') {
        let (_, path) = record
            .split_once('\t')
            .ok_or("Invalid source inventory entry")?;
        if path.is_empty() || !files.insert(path) {
            return Err("The source inventory contains an empty or duplicate path".into());
        }
    }
    if files.len() != proof.source_file_count {
        return Err("The source inventory file count differs from the build proof".into());
    }
    Ok(files)
}

fn product(target: &str) -> Option<&'static Product> {
    PRODUCTS.iter().find(|product| product.target == target)
}

fn cargo_outputs(
    logs: &[Vec<u8>],
    proof: &BuildProof,
) -> Result<HashMap<&'static str, Vec<CargoOutput>>, String> {
    let expected: HashSet<&str> = proof
        .cargo_stdout_sha256
        .iter()
        .map(String::as_str)
        .collect();
    let mut digests = HashSet::new();
    let mut outputs: HashMap<&'static str, Vec<CargoOutput>> = HashMap::new();
    for log in logs {
        let digest = sha256(log);
        if !expected.contains(digest.as_str()) || !digests.insert(digest.clone()) {
            return Err("Unexpected or repeated Cargo output digest".into());
        }
        let text = std::str::from_utf8(log).map_err(|_| "Cargo output is not UTF-8")?;
        let mut finished = false;
        for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
            if finished {
                return Err("Data follows Cargo build completion".into());
            }
            if !line.starts_with('{') {
                continue;
            }
            let message: serde_json::Value =
                serde_json::from_str(line).map_err(|_| "Invalid message in Cargo output")?;
            match message["reason"].as_str() {
                Some("build-finished") => {
                    if message["success"] != true {
                        return Err("Cargo build did not finish successfully".into());
                    }
                    finished = true;
                }
                Some("compiler-artifact") => {
                    if let Some(role) = message["target"]["name"].as_str().and_then(product) {
                        let artifact = serde_json::from_value(message)
                            .map_err(|_| format!("{} has an invalid Cargo record", role.file))?;
                        let output = CargoOutput {
                            digest: digest.clone(),
                            artifact,
                        };
                        outputs.entry(role.target).or_default().push(output);
                    }
                }
                _ => {}
            }
        }
        if !finished {
            return Err("Successful Cargo completion is missing".into());
        }
    }
    if expected.len() != digests.len() {
        return Err("A Cargo output named in the build proof is missing".into());
    }
    Ok(outputs)
}

fn path_under_tools(root: &str, path: &str) -> Result<String, String> {
    let normalized = path.replace('\\', "/");
    let relative = normalized
        .strip_prefix(root)
        .and_then(|rest| rest.strip_prefix('/'))
        .filter(|rest| {
            rest.split('/')
                .all(|part| !part.is_empty() && !matches!(part, "." | ".."))
        })
        .ok_or("Cargo path is outside the tools workspace")?;
    Ok(format!("tools/{relative}"))
}

fn unique<T>(mut items: impl Iterator<Item = T>, what: &str) -> Result<Option<T>, String> {
    let first = items.next();
    if items.next().is_some() {
        return Err(format!("Duplicate {what} in Cargo evidence"));
    }
    Ok(first)
}

fn valid_release(role: &Product, release: &ReleaseArtifact) -> bool {
    if release.target != role.target
        || release.file != role.file
        || release.bytes == 0
        || !lowercase_hex(&release.sha256, 64)
        || !matches!(
            release.opt_level.as_str(),
            "0" | "1" | "2" | "3" | "s" | "z"
        )
    {
        return false;
    }
    if role.kind == ImageKind::Exe {
        return release.pe_exports.is_empty();
    }
    let mut actual = HashMap::new();
    for export in &release.pe_exports {
        if export.name.is_empty()
            || export.rva == 0
            || actual.insert(export.name.as_str(), export.kind).is_some()
        {
            return false;
        }
    }
    role.exports
        .iter()
        .all(|(name, kind)| actual.get(name) == Some(kind))
}

fn filename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or("")
}

fn select_cargo(
    role: &Product,
    metadata: &CargoMetadata,
    root: &str,
    tracked: &HashSet<&str>,
    outputs: &[CargoOutput],
    pe: Option<(&ReleaseArtifact, &str)>,
) -> Result<Verification, String> {
    let package = unique(
        metadata
            .packages
            .iter()
            .filter(|p| p.name == role.package && metadata.workspace_members.contains(&p.id)),
        "workspace package",
    )?;
    let declared = package
        .map(|p| {
            unique(
                p.targets.iter().filter(|t| t.name == role.target),
                "package target",
            )
            .map(|target| target.map(|t| (p, t)))
        })
        .transpose()?
        .flatten();
    let Some((package, target)) = declared else {
        if !outputs.is_empty() || pe.is_some() {
            return Err("Cargo target is missing from metadata but output evidence exists".into());
        }
        return Ok(Verification::Missing {
            reason: MissingReason::CargoTargetMissing,
        });
    };

    let manifest_path = path_under_tools(root, &package.manifest_path)?;
    let source_path = path_under_tools(root, &target.src_path)?;
    let expected_kind = match role.kind {
        ImageKind::Exe => "bin",
        ImageKind::Dll => "cdylib",
    };
    if manifest_path != format!("tools/{}/Cargo.toml", role.package)
        || !tracked.contains(manifest_path.as_str())
        || !tracked.contains(source_path.as_str())
        || !target.kind.iter().any(|kind| kind == expected_kind)
        || !target.crate_types.iter().any(|kind| kind == expected_kind)
    {
        return Err(
            "Cargo target metadata differs from the expected tracked source and role".into(),
        );
    }
    let extension = match role.kind {
        ImageKind::Exe => ".exe",
        ImageKind::Dll => ".dll",
    };
    // The bin build can also emit libraries as dependencies. A verified role
    // selects the exact Cargo transcript used by its PE verification.
    let output = unique(
        outputs.iter().filter(|output| match pe {
            Some((_, digest)) => output.digest == digest,
            None => output
                .artifact
                .filenames
                .iter()
                .any(|path| filename(path).to_ascii_lowercase().ends_with(extension)),
        }),
        "matching artifact record",
    )?;
    let Some(output) = output else {
        if pe.is_some() {
            return Err("PE verification differs from its Cargo output".into());
        }
        return Ok(Verification::Missing {
            reason: MissingReason::CargoArtifactMissing,
        });
    };

    let record = &output.artifact;
    if record.package_id != package.id
        || record.manifest_path != package.manifest_path
        || record.target != *target
        || record.profile.test
    {
        return Err(
            "Cargo output differs from the expected package, target or release profile".into(),
        );
    }
    let files: Vec<_> = record
        .filenames
        .iter()
        .filter(|path| filename(path).to_ascii_lowercase().ends_with(extension))
        .collect();
    let [file] = files.as_slice() else {
        return Err("Cargo output does not have a unique file for the required role".into());
    };
    if filename(file) != role.file {
        return Err("Cargo output file differs from the manifest role".into());
    }
    match role.kind {
        ImageKind::Exe if record.executable.as_ref() != Some(*file) => {
            return Err("Cargo output executable differs from its filename record".into());
        }
        ImageKind::Dll if record.executable.is_some() => {
            return Err("Cargo output recorded the DLL as an executable".into());
        }
        _ => {}
    }

    let cargo = SelectedCargo {
        package: package.name.clone(),
        version: package.version.clone(),
        manifest_path,
        source_path,
        kind: target.kind.clone(),
        crate_types: target.crate_types.clone(),
        profile: record.profile.clone(),
        features: record.features.clone(),
        cargo_stdout_sha256: output.digest.clone(),
    };
    let Some((release, verified_digest)) = pe else {
        return Ok(Verification::PeVerificationMissing { cargo });
    };
    if verified_digest != output.digest
        || !valid_release(role, release)
        || release.opt_level != record.profile.opt_level
        || release.fresh != record.fresh
    {
        return Err("PE verification differs from its Cargo output or release evidence".into());
    }
    Ok(Verification::Verified {
        release: release.clone(),
        cargo,
    })
}

fn coverage(artifacts: &[Artifact]) -> Coverage {
    if artifacts
        .iter()
        .all(|a| matches!(a.verification, Verification::Verified { .. }))
    {
        Coverage::AllRolesVerified
    } else {
        Coverage::Incomplete
    }
}

fn compose(
    proof: BuildProof,
    inventory: &[u8],
    metadata: &[u8],
    logs: &[Vec<u8>],
    pe: &[PeVerification],
) -> Result<Manifest, String> {
    validate_proof(&proof)?;
    let tracked = source_files(&proof, inventory)?;
    if sha256(metadata) != proof.cargo_metadata_sha256 {
        return Err("The Cargo metadata digest differs from the build proof".into());
    }
    let metadata: CargoMetadata =
        serde_json::from_slice(metadata).map_err(|_| "Cargo metadata is invalid")?;
    let root = metadata.workspace_root.replace('\\', "/");
    if metadata.version != 1 || !root.ends_with("/tools") {
        return Err("Cargo metadata is not format 1 for the tools workspace".into());
    }
    let outputs = cargo_outputs(logs, &proof)?;
    let mut verified = HashMap::new();
    for report in pe {
        if !proof
            .cargo_stdout_sha256
            .contains(&report.cargo_stdout_sha256)
        {
            return Err("PE verification refers to a different Cargo output".into());
        }
        for file in &report.artifacts {
            let role = product(&file.target).ok_or("PE verification contains an unknown target")?;
            if verified
                .insert(role.target, (file, report.cargo_stdout_sha256.as_str()))
                .is_some()
            {
                return Err(format!("{} has duplicate PE verification", role.file));
            }
        }
    }
    let artifacts = PRODUCTS
        .iter()
        .map(|role| {
            let verification = select_cargo(
                role,
                &metadata,
                &root,
                &tracked,
                outputs.get(role.target).map_or(&[], Vec::as_slice),
                verified.get(role.target).copied(),
            )
            .map_err(|error| format!("{}: {error}", role.file))?;
            Ok(Artifact {
                file: role.file.into(),
                target: role.target.into(),
                kind: role.kind,
                verification,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(Manifest {
        schema: SCHEMA.into(),
        artifact_coverage: coverage(&artifacts),
        build: proof,
        artifacts,
        bundle: BundleEvidence {
            expected_entries: PRODUCTS.len() + 2,
            generation: BundleStatus::NotEvaluated,
            publication: BundleStatus::NotEvaluated,
        },
    })
}

fn blockers(manifest: &Manifest) -> Result<Vec<Blocker<'_>>, String> {
    if manifest.schema != SCHEMA {
        return Err("Unsupported release manifest schema".into());
    }
    validate_proof(&manifest.build)?;
    if manifest.artifacts.len() != PRODUCTS.len()
        || manifest.bundle.expected_entries != PRODUCTS.len() + 2
    {
        return Err("Release manifest does not enumerate all required artifact roles".into());
    }
    if manifest.artifact_coverage != coverage(&manifest.artifacts) {
        return Err("Release manifest coverage differs from its artifact results".into());
    }
    let mut blockers = Vec::new();
    for (entry, role) in manifest.artifacts.iter().zip(&PRODUCTS) {
        if (entry.file.as_str(), entry.target.as_str(), entry.kind)
            != (role.file, role.target, role.kind)
        {
            return Err("Release manifest artifact role or order differs".into());
        }
        let reason = match &entry.verification {
            Verification::Verified { release, cargo } => {
                if !valid_release(role, release)
                    || release.opt_level != cargo.profile.opt_level
                    || cargo.profile.test
                    || cargo.package != role.package
                    || !manifest
                        .build
                        .cargo_stdout_sha256
                        .contains(&cargo.cargo_stdout_sha256)
                {
                    return Err(format!(
                        "{} has inconsistent verification evidence",
                        role.file
                    ));
                }
                continue;
            }
            Verification::Missing {
                reason: MissingReason::CargoTargetMissing,
            } => "cargo_target_missing",
            Verification::Missing {
                reason: MissingReason::CargoArtifactMissing,
            } => "cargo_artifact_missing",
            Verification::PeVerificationMissing { .. } => "pe_verification_missing",
        };
        blockers.push(Blocker {
            file: &entry.file,
            reason,
        });
    }
    Ok(blockers)
}

struct PackageImage<'a> {
    release: &'a ReleaseArtifact,
    cargo: &'a SelectedCargo,
    path: PathBuf,
}

fn copy_verified_package_image(
    image: &PackageImage<'_>,
    output: &mut impl io::Write,
) -> Result<(), String> {
    let release = image.release;
    if release.bytes > MAX_PACKAGE_IMAGE_BYTES {
        return Err(format!(
            "{} exceeds the package image size limit",
            release.file
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1); // FILE_SHARE_READ
    }
    let file = options
        .open(&image.path)
        .map_err(|error| format!("Could not open package input {} ({error})", release.file))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("Could not inspect package input {} ({error})", release.file))?;
    let mismatch = || format!("{} differs from the verified release bytes", release.file);
    if !metadata.is_file() || metadata.len() != release.bytes {
        return Err(mismatch());
    }

    let mut reader = file.take(release.bytes + 1);
    let mut digest = Sha256::new();
    let mut count = 0;
    let mut buffer = [0; 32 * 1024];
    loop {
        let size = reader
            .read(&mut buffer)
            .map_err(|error| format!("Could not read package input {} ({error})", release.file))?;
        if size == 0 {
            break;
        }
        let bytes = &buffer[..size];
        digest.update(bytes);
        count += size as u64;
        output
            .write_all(bytes)
            .map_err(|error| format!("Could not write package input {} ({error})", release.file))?;
    }
    if count != release.bytes || format!("{:x}", digest.finalize()) != release.sha256 {
        return Err(mismatch());
    }
    Ok(())
}

fn read_bound_manifest(bytes: &[u8], expected_sha256: &str) -> Result<Manifest, String> {
    if sha256(bytes) != expected_sha256 {
        return Err("Release manifest digest differs".into());
    }
    serde_json::from_slice(bytes).map_err(|error| format!("Invalid evidence JSON ({error})"))
}

fn report_incomplete_package(
    manifest: &Manifest,
    expected_sha256: &str,
    pending: &[Blocker<'_>],
) -> Result<ExitCode, String> {
    print_json(&serde_json::json!({
        "manifest_sha256": expected_sha256,
        "artifact_coverage": manifest.artifact_coverage,
        "verified_package_images": 0,
        "blockers": pending,
    }))?;
    Ok(ExitCode::from(3))
}

fn package_images<'a>(
    manifest: &'a Manifest,
    directory: &Path,
) -> Result<Vec<PackageImage<'a>>, String> {
    if !fs::symlink_metadata(directory)
        .map_err(|error| format!("Could not inspect package input directory ({error})"))?
        .is_dir()
    {
        return Err("Package input directory is not a regular directory".into());
    }
    let mut input_files = HashMap::new();
    let entries = fs::read_dir(directory)
        .map_err(|error| format!("Could not list package inputs ({error})"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("Could not list package input ({error})"))?;
        let name = entry.file_name();
        let Some(role) = PRODUCTS.iter().find(|role| name == role.file) else {
            return Err("Unexpected entry in the package input directory".into());
        };
        if !entry
            .file_type()
            .map_err(|error| format!("Could not inspect package input {} ({error})", role.file))?
            .is_file()
        {
            return Err(format!("{} is not a regular package input", role.file));
        }
        input_files.insert(role.file, entry.path());
    }
    manifest
        .artifacts
        .iter()
        .map(|artifact| {
            let Verification::Verified { release, cargo } = &artifact.verification else {
                return Err("Expected a verified release input".into());
            };
            let path = input_files.remove(release.file.as_str()).ok_or_else(|| {
                format!(
                    "{} is missing from the package input directory",
                    release.file
                )
            })?;
            Ok(PackageImage {
                release,
                cargo,
                path,
            })
        })
        .collect()
}

fn check_package_inputs(
    manifest_bytes: &[u8],
    expected_sha256: &str,
    directory: &Path,
) -> Result<ExitCode, String> {
    let manifest = read_bound_manifest(manifest_bytes, expected_sha256)?;
    let pending = blockers(&manifest)?;
    if !pending.is_empty() {
        return report_incomplete_package(&manifest, expected_sha256, &pending);
    }

    for image in package_images(&manifest, directory)? {
        copy_verified_package_image(&image, &mut io::sink())?;
    }
    print_json(&serde_json::json!({
        "manifest_sha256": expected_sha256,
        "artifact_coverage": manifest.artifact_coverage,
        "verified_package_images": manifest.artifacts.len(),
        "blockers": [],
    }))?;
    Ok(ExitCode::SUCCESS)
}

#[derive(Parser)]
#[command(
    about = "Compose or check the verification evidence for the five Windows product programs"
)]
struct Cli {
    #[command(subcommand)]
    command: Action,
}

const COMPOSE_HELP: &str = r#"1. Keep the proof from EXE verification (PowerShell 7, one report)
   If build-proof.json already contains pe_verification_sha256, skip to
   step 2. Use the saved proof unchanged. Never replace or shorten the array.

   For a legacy proof without that field, repeat verification in the original
   checkout. Use that build's EXE directory ($release) and the receipt hash
   saved by capture-cargo-exes ($receiptSha). If these are unavailable,
   rebuild and verify again. Set $dir to the full path of a fresh folder
   with legacy-proof.json, cargo.jsonl, receipt.json and the verifier.

   & {
       $ErrorActionPreference = 'Stop'
       $proof = Get-Content -Raw -LiteralPath "$dir/legacy-proof.json" |
           ConvertFrom-Json -AsHashtable
       if ($proof.Keys -contains 'pe_verification_sha256') {
           throw 'Use the saved proof unchanged in step 2'
       }
       $head = git rev-parse HEAD
       if ($LASTEXITCODE -ne 0 -or $head -cne $proof.source_sha) {
           throw 'Check out the original build commit'
       }
       $report = & "$dir/civ6-verify-windows-image.exe" cargo-exes `
           "$dir/cargo.jsonl" $release --receipt "$dir/receipt.json" `
           --receipt-sha256 $receiptSha
       if ($LASTEXITCODE -ne 0) { throw 'EXE verification failed' }
       $report | Out-File -LiteralPath "$dir/verified.json" -Encoding utf8 -NoClobber
       $pe = Get-FileHash -LiteralPath "$dir/verified.json" -Algorithm SHA256
       $proof.Add('pe_verification_sha256', @($pe.Hash.ToLowerInvariant()))
       $proof | ConvertTo-Json -Depth 8 |
           Out-File -LiteralPath "$dir/build-proof.json" -Encoding utf8 -NoClobber
   }

   Hash the entire report immediately after saving it, including whitespace
   and line endings. EXE, receipt and Cargo log hashes cannot replace it.
   Keep the proof in trusted storage. Rehashing an unchecked report later
   cannot establish which build produced it.

2. Compose from the saved proof in the build's evidence directory
   Standalone callers using --pe-verification now need the JSON array
   pe_verification_sha256. Save one distinct SHA-256 per report at verification
   time, each with 64 lowercase hexadecimal digits. Repeat --pe-verification
   for every report, in any order. Without reports, omit the array or use [].
   No EXEs will be verified in that case.

   $ErrorActionPreference = 'Stop'
   .\civ6-release-manifest.exe compose build-proof.json inputs.git-tree `
       metadata.json --cargo-output cargo.jsonl `
       --pe-verification verified.json --output manifest.json
   if ($LASTEXITCODE -ne 0) { throw 'Manifest creation failed' }

3. Check coverage before continuing
   Use a new output path for each attempt. If compose fails, stop and ignore
   any existing manifest. Exit 0 from compose means a manifest was written.
   For check-artifacts, exit 0 means complete, 3 means evidence is missing,
   and any other nonzero code means the check failed. If you call a separate
   script, check its exit code before continuing in the caller.

   & {
       $ErrorActionPreference = 'Stop'
       $PSNativeCommandUseErrorActionPreference = $false
       .\civ6-release-manifest.exe check-artifacts manifest.json
   }
   $status = $LASTEXITCODE
   if ($status -eq 3) {
       if ($PSCommandPath -and $MyInvocation.InvocationName -ne '.') { exit 3 }
       throw 'Required evidence is missing (exit 3)'
   }
   if ($status -ne 0) { throw "check-artifacts failed (exit $status)" }"#;

#[derive(Subcommand)]
enum Action {
    /// Compose a manifest from an existing build proof, input inventory, Cargo and PE results.
    #[command(
        after_help = "See 'compose --help' for the PowerShell example and migration steps.",
        after_long_help = COMPOSE_HELP
    )]
    Compose {
        /// JSON proof for this build, including pe_verification_sha256 when supplying reports.
        build_proof: PathBuf,
        /// Verified input inventory for the same checkout.
        source_inventory: PathBuf,
        /// Cargo metadata JSON from this build.
        cargo_metadata: PathBuf,
        /// Original Cargo output file. Repeat for each build phase.
        #[arg(long = "cargo-output", required = true)]
        logs: Vec<PathBuf>,
        /// PE report file. Save its full-file SHA-256 at verification time.
        #[arg(long = "pe-verification")]
        pe: Vec<PathBuf>,
        /// New manifest path. Existing files are never overwritten.
        #[arg(long)]
        output: PathBuf,
    },
    /// Report blocking roles. Exit 3 for incomplete artifact evidence.
    CheckArtifacts { manifest: PathBuf },
    /// Check staged images against the manifest digest retained from the build.
    CheckPackageInputs {
        manifest: PathBuf,
        directory: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
    },
    /// Build a ZIP from a complete release manifest and its verified package inputs.
    PrepareBundle {
        manifest: PathBuf,
        directory: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        cargo_metadata: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_EVIDENCE_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("Could not read manifest evidence ({error})"))?;
    if bytes.len() as u64 > MAX_EVIDENCE_BYTES {
        return Err("Manifest evidence exceeds 16 MiB".into());
    }
    Ok(bytes)
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    serde_json::from_slice(&read(path)?).map_err(|error| format!("Invalid evidence JSON ({error})"))
}

fn read_pe_reports(paths: &[PathBuf], expected: &[String]) -> Result<Vec<PeVerification>, String> {
    // Two fresh Cargo builds can emit identical JSON for different EXE bytes.
    // Check each raw report once and deserialize the exact bytes we hashed.
    let mut remaining: HashSet<_> = expected.iter().map(String::as_str).collect();
    if paths.len() != expected.len() || remaining.len() != expected.len() {
        return Err("Expected one distinct PE verification digest per report".into());
    }
    paths
        .iter()
        .map(|path| {
            let bytes = read(path)?;
            if !remaining.remove(sha256(&bytes).as_str()) {
                return Err("PE verification digest differs from the build proof".into());
            }
            serde_json::from_slice(&bytes).map_err(|_| "Invalid PE verification JSON".into())
        })
        .collect()
}

fn print_json(value: &impl Serialize) -> Result<(), String> {
    use std::io::Write;
    let mut stdout = io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, value).map_err(|e| e.to_string())?;
    writeln!(stdout).map_err(|e| e.to_string())
}

fn write_manifest(path: &Path, manifest: &Manifest) -> Result<(), String> {
    use std::io::Write;

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| format!("Could not create the temporary manifest ({error})"))?;
    serde_json::to_writer_pretty(&mut file, manifest).map_err(|error| error.to_string())?;
    writeln!(file).map_err(|error| error.to_string())?;
    file.persist_noclobber(path).map(|_| ()).map_err(|error| {
        format!(
            "Could not create the manifest without overwriting ({})",
            error.error
        )
    })
}

fn run(command: Action) -> Result<ExitCode, String> {
    match command {
        Action::Compose {
            build_proof,
            source_inventory,
            cargo_metadata,
            logs,
            pe,
            output,
        } => {
            let proof: ComposeProof = read_json(&build_proof)?;
            let logs = logs
                .iter()
                .map(|path| read(path))
                .collect::<Result<Vec<_>, _>>()?;
            let reports = read_pe_reports(&pe, &proof.pe_verification_sha256)?;
            let manifest = compose(
                proof.build,
                &read(&source_inventory)?,
                &read(&cargo_metadata)?,
                &logs,
                &reports,
            )?;
            write_manifest(&output, &manifest)?;
            Ok(ExitCode::SUCCESS)
        }
        Action::CheckPackageInputs {
            manifest,
            directory,
            manifest_sha256,
        } => check_package_inputs(&read(&manifest)?, &manifest_sha256, &directory),
        Action::PrepareBundle {
            manifest,
            directory,
            manifest_sha256,
            cargo_metadata,
            output,
        } => bundle::prepare_bundle(
            &read(&manifest)?,
            &manifest_sha256,
            &directory,
            &read(&cargo_metadata)?,
            &output,
        ),
        Action::CheckArtifacts { manifest } => {
            let manifest: Manifest = read_json(&manifest)?;
            let blockers = blockers(&manifest)?;
            print_json(&serde_json::json!({
                "artifact_coverage": manifest.artifact_coverage,
                "blockers": blockers,
            }))?;
            if blockers.is_empty() {
                Ok(ExitCode::SUCCESS)
            } else {
                Ok(ExitCode::from(3))
            }
        }
    }
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(status) => status,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[path = "civ6-release-manifest/tests.rs"]
mod tests;
