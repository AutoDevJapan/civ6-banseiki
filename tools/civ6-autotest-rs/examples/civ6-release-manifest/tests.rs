use super::*;
use serde_json::{json, Value};

const FIRST: &str = "civ6-autotest.exe";
const TEST_SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const TEST_TREE: &str = "1111111111111111111111111111111111111111";
const HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

fn cargo_kind(role: &Product) -> Vec<&'static str> {
    match role.kind {
        ImageKind::Exe => vec!["bin"],
        ImageKind::Dll => vec!["cdylib", "rlib"],
    }
}

fn source(role: &Product) -> String {
    match role.kind {
        ImageKind::Exe => format!("{}/src/bin/{}.rs", role.package, role.target),
        ImageKind::Dll => format!("{}/src/lib.rs", role.package),
    }
}

fn target(role: &Product) -> Value {
    json!({
        "name": role.target,
        "src_path": format!("/checkout/tools/{}", source(role)),
        "kind": cargo_kind(role),
        "crate_types": cargo_kind(role),
    })
}

fn cargo_record(role: &Product) -> Value {
    let file = format!("/checkout/target/release/{}", role.file);
    json!({
        "reason":"compiler-artifact",
        "package_id":role.package,
        "manifest_path":format!("/checkout/tools/{}/Cargo.toml",role.package),
        "target":target(role),
        "profile":{"opt_level":"s","debuginfo":"line-tables-only","debug_assertions":false,"overflow_checks":true,"test":false},
        "features":["fixture"],
        "executable":(role.kind == ImageKind::Exe).then_some(&file),
        "filenames":[file,format!("/checkout/target/release/{}.pdb",role.target)],
        "fresh":true
    })
}

fn cargo_log(records: &[Value]) -> Vec<u8> {
    let mut log = Vec::new();
    for record in records {
        serde_json::to_writer(&mut log, record).unwrap();
        log.push(b'\n');
    }
    log.extend_from_slice(b"{\"reason\":\"build-finished\",\"success\":true}\n");
    log
}

struct Fixture {
    inventory: Vec<u8>,
    count: usize,
    metadata: Vec<u8>,
    records: Vec<Value>,
    pe: PeVerification,
}

// Each stage requires all preceding evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum DllEvidence {
    Undeclared,
    Declared,
    Built,
    Verified,
}

impl Fixture {
    fn new(declared: usize, built: usize, verified: usize) -> Self {
        let mut declared_packages = Vec::new();
        let mut files = Vec::new();
        for role in &PRODUCTS[..declared] {
            files.push(format!("tools/{}", source(role)));
            if !declared_packages.contains(&role.package) {
                declared_packages.push(role.package);
                files.push(format!("tools/{}/Cargo.toml", role.package));
            }
        }
        let packages = declared_packages
            .iter()
            .map(|name| {
                let targets: Vec<_> = PRODUCTS[..declared]
                    .iter()
                    .filter(|role| role.package == *name)
                    .map(target)
                    .collect();
                json!({
                    "id":name,
                    "name":name,
                    "version":"0.1.0",
                    "manifest_path":format!("/checkout/tools/{name}/Cargo.toml"),
                    "targets":targets,
                })
            })
            .collect::<Vec<_>>();
        let metadata = serde_json::to_vec(&json!({
            "version":1,
            "workspace_root":"/checkout/tools",
            "workspace_members": declared_packages,
            "packages":packages,
        }))
        .unwrap();
        files.sort();
        let mut inventory = format!("civ6-git-build-inputs/v1\n{TEST_SHA}\n{TEST_TREE}\n");
        for file in &files {
            inventory.push_str(&format!("100644 blob {TEST_TREE}       1\t{file}\0"));
        }
        let records = PRODUCTS[..built].iter().map(cargo_record).collect();
        let artifacts = PRODUCTS[..verified]
            .iter()
            .enumerate()
            .map(|(i, role)| ReleaseArtifact {
                target: role.target.into(),
                file: role.file.into(),
                bytes: i as u64 + 10,
                sha256: format!("{:064x}", i + 1),
                opt_level: "s".into(),
                fresh: true,
                pe_exports: role
                    .exports
                    .iter()
                    .enumerate()
                    .map(|(i, (name, kind))| PeExport {
                        name: (*name).into(),
                        kind: *kind,
                        rva: 4096 + i as u32 * 8,
                    })
                    .collect(),
            })
            .collect();
        let mut f = Self {
            inventory: inventory.into_bytes(),
            count: files.len(),
            metadata,
            records,
            pe: PeVerification {
                cargo_stdout_sha256: String::new(),
                artifacts,
            },
        };
        f.pe.cargo_stdout_sha256 = sha256(&f.log());
        f
    }

    fn log(&self) -> Vec<u8> {
        cargo_log(&self.records)
    }

    fn limit_dll_evidence(&mut self, bridge: DllEvidence, bootstrap: DllEvidence) {
        let mut metadata: Value = serde_json::from_slice(&self.metadata).unwrap();
        for (file, state) in [
            (NATIVE_BRIDGE_DLL_NAME, bridge),
            (BOOTSTRAP_DLL_NAME, bootstrap),
        ] {
            let role = PRODUCTS.iter().find(|role| role.file == file).unwrap();
            if state < DllEvidence::Declared {
                metadata["workspace_members"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|id| id != role.package);
                metadata["packages"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|p| p["name"] != role.package);
            }
            if state < DllEvidence::Built {
                self.records.retain(|r| r["target"]["name"] != role.target);
            }
            if state < DllEvidence::Verified {
                self.pe.artifacts.retain(|a| a.file != file);
            }
        }
        self.metadata = serde_json::to_vec(&metadata).unwrap();
        self.pe.cargo_stdout_sha256 = sha256(&self.log());
    }

    fn proof(&self, logs: &[Vec<u8>]) -> BuildProof {
        BuildProof {
            source_sha: TEST_SHA.into(),
            source_tree: TEST_TREE.into(),
            source_file_count: self.count,
            source_inventory_sha256: sha256(&self.inventory),
            cargo_metadata_sha256: sha256(&self.metadata),
            cargo_stdout_sha256: logs.iter().map(|log| sha256(log)).collect(),
        }
    }

    fn compose(&self) -> Result<Manifest, String> {
        let logs = [self.log()];
        compose(
            self.proof(&logs),
            &self.inventory,
            &self.metadata,
            &logs,
            std::slice::from_ref(&self.pe),
        )
    }
}

#[test]
fn preserves_two_existing_pe_results_and_marks_the_other_three_missing() {
    let f = Fixture::new(2, 2, 2);
    let manifest = f.compose().unwrap();
    let persisted = serde_json::to_vec(&manifest).unwrap();
    let on_disk: Manifest = serde_json::from_slice(&persisted).unwrap();
    assert_eq!(on_disk.artifact_coverage, Coverage::Incomplete);
    for (entry, expected) in on_disk.artifacts.iter().zip(&f.pe.artifacts) {
        let Verification::Verified { release, cargo } = &entry.verification else {
            panic!("expected a verified artifact");
        };
        assert_eq!(release, expected);
        assert_eq!(cargo.profile.opt_level, "s");
        assert_eq!(cargo.features, ["fixture"]);
        assert!(cargo.source_path.starts_with("tools/"));
    }
    let missing = blockers(&on_disk).unwrap();
    assert_eq!(missing.len(), 3);
    assert!(missing
        .iter()
        .all(|entry| entry.reason == "cargo_target_missing"));
    let text = String::from_utf8(persisted).unwrap();
    assert!(!text.contains("/checkout/"));
    let json: Value = serde_json::from_str(&text).unwrap();
    for item in &json["artifacts"].as_array().unwrap()[2..] {
        assert!(item["verification"].get("release").is_none());
    }
}

#[test]
fn identifies_declared_unbuilt_targets_and_built_unverified_targets() {
    let f = Fixture::new(5, 3, 2);
    let manifest = f.compose().unwrap();
    let missing = blockers(&manifest).unwrap();
    assert_eq!(
        missing
            .iter()
            .map(|b| (b.file, b.reason))
            .collect::<Vec<_>>(),
        [
            ("civ6-bootstrap-scene.exe", "pe_verification_missing"),
            ("civ6_native_bridge_rs.dll", "cargo_artifact_missing"),
            ("civ6_bootstrap_rs.dll", "cargo_artifact_missing"),
        ]
    );
}

#[test]
fn accepts_full_role_evidence_in_the_same_schema_and_rejects_forged_coverage() {
    let f = Fixture::new(5, 5, 5);
    let manifest = f.compose().unwrap();
    assert_eq!(manifest.schema, SCHEMA);
    assert_eq!(manifest.artifact_coverage, Coverage::AllRolesVerified);
    assert!(blockers(&manifest).unwrap().is_empty());
    let mut partial = Fixture::new(2, 2, 2).compose().unwrap();
    partial.artifact_coverage = Coverage::AllRolesVerified;
    assert!(blockers(&partial).unwrap_err().contains("coverage"));
}

#[test]
fn rejects_an_inventory_tampered_after_the_build_proof() {
    let mut f = Fixture::new(2, 2, 2);
    let logs = [f.log()];
    let proof = f.proof(&logs);
    f.inventory.push(0);
    assert!(compose(proof, &f.inventory, &f.metadata, &logs, &[])
        .unwrap_err()
        .contains("source inventory digest"));
}

#[test]
fn rejects_a_missing_target_reported_as_verified_or_a_swapped_cargo_filename() {
    let mut f = Fixture::new(2, 2, 3);
    assert!(f.compose().unwrap_err().contains("Cargo target"));
    f.pe.artifacts.pop();
    f.records[0]["filenames"] = f.records[1]["filenames"].clone();
    f.pe.cargo_stdout_sha256 = sha256(&f.log());
    let error = f.compose().unwrap_err();
    assert!(
        error.contains(FIRST) && error.contains("Cargo output"),
        "{error}"
    );
}

#[test]
fn rejects_pe_records_from_another_build_and_failed_cargo_completion() {
    let mut f = Fixture::new(2, 2, 2);
    f.pe.cargo_stdout_sha256 = HASH.into();
    assert!(f.compose().unwrap_err().contains("different Cargo output"));
    let mut log = f.log();
    let suffix = b"{\"reason\":\"build-finished\",\"success\":true}\n";
    log.truncate(log.len() - suffix.len());
    log.extend_from_slice(b"{\"reason\":\"build-finished\",\"success\":false}\n");
    let logs = [log];
    assert!(
        compose(f.proof(&logs), &f.inventory, &f.metadata, &logs, &[])
            .unwrap_err()
            .contains("did not finish successfully")
    );
}

#[test]
fn keeps_bundle_generation_and_publication_outside_artifact_coverage() {
    let manifest = Fixture::new(5, 5, 5).compose().unwrap();
    let json = serde_json::to_value(&manifest).unwrap();
    assert_eq!(json["artifact_coverage"], "all_roles_verified");
    assert_eq!(json["bundle"]["expected_entries"], 7);
    assert_eq!(json["bundle"]["generation"], "not_evaluated");
    assert_eq!(json["bundle"]["publication"], "not_evaluated");
}

#[test]
fn requires_the_dll_export_names_and_kinds() {
    let mut f = Fixture::new(5, 5, 5);
    f.pe.artifacts[3].pe_exports.pop();
    assert!(f.compose().unwrap_err().contains("PE verification"));
    let mut f = Fixture::new(5, 5, 5);
    f.pe.artifacts[4].pe_exports[0].kind = ExportKind::Data;
    assert!(f.compose().unwrap_err().contains("PE verification"));
}

#[test]
fn preserves_an_existing_manifest_file() {
    let directory = tempfile::tempdir().unwrap();
    let output = directory.path().join("manifest.json");
    std::fs::write(&output, b"previous manifest").unwrap();
    let manifest = Fixture::new(2, 2, 2).compose().unwrap();
    assert!(write_manifest(&output, &manifest).is_err());
    assert_eq!(std::fs::read(&output).unwrap(), b"previous manifest");
    let new_path = directory.path().join("candidate.json");
    write_manifest(&new_path, &manifest).unwrap();
    let checked: Manifest = read_json(&new_path).unwrap();
    assert_eq!(blockers(&checked).unwrap().len(), 3);
}

#[test]
fn compose_binds_pe_bytes_even_when_fresh_builds_have_identical_cargo_output() {
    let f = Fixture::new(3, 3, 3);
    let log = f.log();
    let report = json!({
        "cargo_stdout_sha256": f.pe.cargo_stdout_sha256,
        "artifacts": f.pe.artifacts,
    });
    let current = serde_json::to_vec(&report).unwrap();
    let mut old = report.clone();
    old["artifacts"][2]["sha256"] = json!(HASH);
    let stale = serde_json::to_vec(&old).unwrap();
    assert_eq!(current.len(), stale.len());

    let mut proof = serde_json::to_value(f.proof(std::slice::from_ref(&log))).unwrap();
    proof["pe_verification_sha256"] = json!([sha256(&current)]);
    let temp = tempfile::tempdir().unwrap();
    let path = |name: &str| temp.path().join(name);
    std::fs::write(path("proof"), serde_json::to_vec(&proof).unwrap()).unwrap();
    std::fs::write(path("inventory"), &f.inventory).unwrap();
    std::fs::write(path("metadata"), &f.metadata).unwrap();
    std::fs::write(path("cargo"), log).unwrap();
    let attempt = || {
        run(Action::Compose {
            build_proof: path("proof"),
            source_inventory: path("inventory"),
            cargo_metadata: path("metadata"),
            logs: vec![path("cargo")],
            pe: vec![path("pe")],
            output: path("manifest"),
        })
    };

    std::fs::write(path("pe"), stale).unwrap();
    assert_eq!(
        attempt().unwrap_err(),
        "PE verification digest differs from the build proof"
    );
    assert!(!path("manifest").exists());
    std::fs::write(path("pe"), current).unwrap();
    assert_eq!(attempt().unwrap(), ExitCode::SUCCESS);
    let manifest: Value = read_json(&path("manifest")).unwrap();
    assert_eq!(
        manifest["artifacts"][2]["verification"]["release"],
        report["artifacts"][2]
    );
    assert!(manifest["build"].get("pe_verification_sha256").is_none());
}

#[test]
fn pe_report_digests_must_match_once_each_in_any_order() {
    let dir = tempfile::tempdir().unwrap();
    let report = br#"{"cargo_stdout_sha256":"first","artifacts":[]}"#;
    let other = br#"{"cargo_stdout_sha256":"second","artifacts":[]}"#;
    let paths = [dir.path().join("first"), dir.path().join("second")];
    std::fs::write(&paths[0], report).unwrap();
    std::fs::write(&paths[1], other).unwrap();
    let hashes = [sha256(other), sha256(report)];
    assert_eq!(read_pe_reports(&paths, &hashes).unwrap().len(), 2);
    assert!(read_pe_reports(&[], &[]).unwrap().is_empty());
    assert!(read_pe_reports(&paths, &[]).is_err());
    assert!(read_pe_reports(&paths[..1], &hashes).is_err());
    assert!(read_pe_reports(&paths, &[sha256(report), sha256(report)]).is_err());
    std::fs::write(&paths[1], report).unwrap();
    assert!(read_pe_reports(&paths, &hashes).is_err());
}

#[test]
fn binds_each_pe_report_to_its_own_cargo_build_phase() {
    let f = Fixture::new(5, 5, 5);
    let mut host_records = f.records[..3].to_vec();
    let mut host_dependency = f.records[3].clone();
    host_dependency["filenames"] = json!(["/checkout/host/release/civ6_native_bridge_rs.rlib"]);
    host_records.push(host_dependency);
    let logs = [cargo_log(&f.records[3..]), cargo_log(&host_records)];
    let proof = f.proof(&logs);
    let mut reports = [
        PeVerification {
            cargo_stdout_sha256: sha256(&logs[1]),
            artifacts: f.pe.artifacts[..3].to_vec(),
        },
        PeVerification {
            cargo_stdout_sha256: sha256(&logs[0]),
            artifacts: f.pe.artifacts[3..].to_vec(),
        },
    ];
    let manifest = compose(proof.clone(), &f.inventory, &f.metadata, &logs, &reports).unwrap();
    assert_eq!(manifest.artifact_coverage, Coverage::AllRolesVerified);
    reports[1].cargo_stdout_sha256 = sha256(&logs[1]);
    let failure = compose(proof, &f.inventory, &f.metadata, &logs, &reports).unwrap_err();
    assert!(
        failure.contains("civ6_native_bridge_rs.dll: Cargo output does not have a unique file"),
        "{failure}"
    );
}

fn staged_fixture() -> (tempfile::TempDir, Fixture) {
    let directory = tempfile::tempdir().unwrap();
    let mut fixture = Fixture::new(5, 5, 5);
    for (index, release) in fixture.pe.artifacts.iter_mut().enumerate() {
        let bytes = vec![index as u8 + 1; release.bytes as usize];
        release.sha256 = sha256(&bytes);
        std::fs::write(directory.path().join(&release.file), bytes).unwrap();
    }
    (directory, fixture)
}

fn package_fixture() -> (tempfile::TempDir, Vec<u8>, Vec<u8>) {
    let (directory, fixture) = staged_fixture();
    let manifest = fixture.compose().unwrap();
    let mut serialized = serde_json::to_vec_pretty(&manifest).unwrap();
    serialized.push(b'\n');
    (directory, serialized, fixture.metadata)
}

#[test]
fn accepts_staged_binaries_from_the_held_manifest() {
    let (directory, manifest, _) = package_fixture();
    assert_eq!(
        check_package_inputs(&manifest, &sha256(&manifest), directory.path()).unwrap(),
        ExitCode::SUCCESS
    );
}

#[test]
fn rejects_a_same_size_replacement_after_pe_verification() {
    let (directory, manifest, _) = package_fixture();
    let bridge = directory.path().join(NATIVE_BRIDGE_DLL_NAME);
    let mut bytes = std::fs::read(&bridge).unwrap();
    bytes[0] ^= 1;
    std::fs::write(&bridge, bytes).unwrap();

    let error = check_package_inputs(&manifest, &sha256(&manifest), directory.path()).unwrap_err();
    assert_eq!(
        error,
        "civ6_native_bridge_rs.dll differs from the verified release bytes"
    );
}

#[test]
fn requires_the_held_manifest_digest_before_accepting_package_inputs() {
    let (directory, mut manifest, _) = package_fixture();
    let held = sha256(&manifest);
    manifest.push(b' ');
    let error = check_package_inputs(&manifest, &held, directory.path()).unwrap_err();
    assert_eq!(error, "Release manifest digest differs");
}

#[test]
fn incomplete_current_evidence_cannot_admit_package_inputs() {
    let manifest = Fixture::new(3, 3, 3).compose().unwrap();
    let bytes = serde_json::to_vec(&manifest).unwrap();
    let directory = tempfile::tempdir().unwrap();
    assert_eq!(
        check_package_inputs(
            &bytes,
            &sha256(&bytes),
            &directory.path().join("unavailable")
        )
        .unwrap(),
        ExitCode::from(3)
    );
}

#[test]
fn package_directory_requires_exact_artifact_names() {
    let (directory, manifest, _) = package_fixture();
    std::fs::rename(
        directory.path().join(NATIVE_BRIDGE_DLL_NAME),
        directory.path().join("CIV6_NATIVE_BRIDGE_RS.DLL"),
    )
    .unwrap();
    let error = check_package_inputs(&manifest, &sha256(&manifest), directory.path()).unwrap_err();
    assert_eq!(error, "Unexpected entry in the package input directory");
}

#[test]
fn prepares_seven_exact_zip_entries_from_verified_package_inputs() {
    let (directory, manifest, metadata) = package_fixture();
    let output = tempfile::tempdir().unwrap();
    let manifest_path = output.path().join("verified-manifest.json");
    let metadata_path = output.path().join("build-metadata.json");
    let zip_path = output.path().join("prepared.zip");
    let manifest_digest = sha256(&manifest);
    std::fs::write(&manifest_path, &manifest).unwrap();
    std::fs::write(&metadata_path, &metadata).unwrap();
    assert_eq!(
        run(Action::PrepareBundle {
            manifest: manifest_path,
            directory: directory.path().to_owned(),
            cargo_metadata: metadata_path,
            manifest_sha256: manifest_digest.clone(),
            output: zip_path.clone(),
        })
        .unwrap(),
        ExitCode::SUCCESS
    );

    let mut zip = zip::ZipArchive::new(File::open(&zip_path).unwrap()).unwrap();
    assert_eq!(zip.len(), 7);
    for (index, role) in PRODUCTS.iter().enumerate() {
        let mut entry = zip.by_index(index).unwrap();
        assert_eq!(entry.name(), role.file);
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).unwrap();
        assert_eq!(
            bytes,
            std::fs::read(directory.path().join(role.file)).unwrap()
        );
    }
    let mut archived_manifest = Vec::new();
    zip.by_name("manifest.json")
        .unwrap()
        .read_to_end(&mut archived_manifest)
        .unwrap();
    assert_eq!(archived_manifest, manifest);

    let selected: Value =
        serde_json::from_reader(zip.by_name("cargo-artifacts.json").unwrap()).unwrap();
    assert_eq!(selected["schema"], "civ6-windows-selected-cargo/v1");
    assert_eq!(selected["manifest_sha256"], manifest_digest);
    assert_eq!(selected["source_sha"], TEST_SHA);
    assert_eq!(selected["source_tree"], TEST_TREE);
    assert_eq!(selected["cargo_metadata_sha256"], sha256(&metadata));
    let records = selected["records"].as_array().unwrap();
    assert_eq!(records.len(), PRODUCTS.len());
    for (record, role) in records.iter().zip(&PRODUCTS) {
        assert_eq!(record["file"], role.file);
        assert_eq!(record["target"], role.target);
        assert_eq!(record["cargo"]["package"], role.package);
    }
    assert!(String::from_utf8_lossy(&metadata).contains("/checkout/tools"));
    assert!(!selected.to_string().contains("/checkout/"));
}

#[test]
fn package_preparation_requires_independent_evidence_for_both_dlls() {
    use DllEvidence::*;
    let cases = [
        (Undeclared, Some("cargo_target_missing")),
        (Declared, Some("cargo_artifact_missing")),
        (Built, Some("pe_verification_missing")),
        (Verified, None),
    ];
    for (bridge, bridge_reason) in cases {
        for (bootstrap, bootstrap_reason) in cases {
            let case = format!("bridge={bridge:?}, bootstrap={bootstrap:?}");
            // All five inert files are present. Only the evidence varies.
            let (directory, mut fixture) = staged_fixture();
            fixture.limit_dll_evidence(bridge, bootstrap);
            let manifest = fixture.compose().unwrap_or_else(|e| panic!("{case}: {e}"));
            let expected: Vec<_> = [
                (NATIVE_BRIDGE_DLL_NAME, bridge_reason),
                (BOOTSTRAP_DLL_NAME, bootstrap_reason),
            ]
            .into_iter()
            .filter_map(|(file, reason)| reason.map(|reason| Blocker { file, reason }))
            .collect();
            assert_eq!(blockers(&manifest).unwrap(), expected, "{case}");

            let bytes = serde_json::to_vec(&manifest).unwrap();
            let digest = sha256(&bytes);
            let output = tempfile::tempdir().unwrap();
            let zip = output.path().join("prepared.zip");
            let (coverage, status) = if expected.is_empty() {
                (Coverage::AllRolesVerified, ExitCode::SUCCESS)
            } else {
                (Coverage::Incomplete, ExitCode::from(3))
            };
            assert_eq!(manifest.artifact_coverage, coverage, "{case}");
            assert_eq!(
                check_package_inputs(&bytes, &digest, directory.path()).unwrap(),
                status,
                "{case}"
            );
            assert_eq!(
                bundle::prepare_bundle(&bytes, &digest, directory.path(), &fixture.metadata, &zip)
                    .unwrap(),
                status,
                "{case}"
            );
            if expected.is_empty() {
                assert!(zip.is_file(), "{case}");
            } else {
                assert_eq!(fs::read_dir(output.path()).unwrap().count(), 0, "{case}");
            }
        }
    }
}

#[test]
fn missing_package_image_leaves_no_bundle() {
    let (directory, manifest, metadata) = package_fixture();
    std::fs::remove_file(directory.path().join(BOOTSTRAP_DLL_NAME)).unwrap();
    let output = tempfile::tempdir().unwrap();
    let zip_path = output.path().join("missing.zip");
    assert_eq!(
        bundle::prepare_bundle(
            &manifest,
            &sha256(&manifest),
            directory.path(),
            &metadata,
            &zip_path,
        )
        .unwrap_err(),
        "civ6_bootstrap_rs.dll is missing from the package input directory"
    );
    assert_eq!(std::fs::read_dir(output.path()).unwrap().count(), 0);
}

#[test]
fn replaces_no_zip_when_an_image_changes_after_preflight() {
    let (directory, manifest, metadata) = package_fixture();
    let held = sha256(&manifest);
    assert_eq!(
        check_package_inputs(&manifest, &held, directory.path()).unwrap(),
        ExitCode::SUCCESS
    );
    let last = directory.path().join(BOOTSTRAP_DLL_NAME);
    let mut bytes = std::fs::read(&last).unwrap();
    bytes[0] ^= 1;
    std::fs::write(&last, bytes).unwrap();

    let output = tempfile::tempdir().unwrap();
    let zip_path = output.path().join("replaced.zip");
    assert_eq!(
        bundle::prepare_bundle(&manifest, &held, directory.path(), &metadata, &zip_path)
            .unwrap_err(),
        "civ6_bootstrap_rs.dll differs from the verified release bytes"
    );
    assert_eq!(std::fs::read_dir(output.path()).unwrap().count(), 0);
}

#[test]
fn requires_both_held_document_digests_before_preparing_a_bundle() {
    let (directory, mut manifest, mut metadata) = package_fixture();
    let manifest_digest = sha256(&manifest);
    let output = tempfile::tempdir().unwrap();
    let zip_path = output.path().join("documents.zip");
    metadata.push(b'\n');
    assert_eq!(
        bundle::prepare_bundle(
            &manifest,
            &manifest_digest,
            directory.path(),
            &metadata,
            &zip_path,
        )
        .unwrap_err(),
        "Cargo metadata digest differs from the build proof"
    );
    metadata.pop();
    manifest.push(b'\n');
    assert_eq!(
        bundle::prepare_bundle(
            &manifest,
            &manifest_digest,
            directory.path(),
            &metadata,
            &zip_path,
        )
        .unwrap_err(),
        "Release manifest digest differs"
    );
    assert_eq!(std::fs::read_dir(output.path()).unwrap().count(), 0);
}

#[test]
fn preserves_a_previous_bundle_at_the_output_path() {
    let (directory, manifest, metadata) = package_fixture();
    let output = tempfile::tempdir().unwrap();
    let zip_path = output.path().join("existing.zip");
    std::fs::write(&zip_path, b"previous bundle").unwrap();
    let error = bundle::prepare_bundle(
        &manifest,
        &sha256(&manifest),
        directory.path(),
        &metadata,
        &zip_path,
    )
    .unwrap_err();
    assert!(
        error.starts_with("Could not save the ZIP without overwriting"),
        "{error}"
    );
    assert_eq!(std::fs::read(zip_path).unwrap(), b"previous bundle");
    assert_eq!(std::fs::read_dir(output.path()).unwrap().count(), 1);
}
