use std::{
    io::{self, Seek, Write},
    path::Path,
};

use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use zip::{write::SimpleFileOptions, CompressionMethod, DateTime, ZipWriter};

use super::{
    blockers, copy_verified_package_image, package_images, print_json, read_bound_manifest,
    report_incomplete_package, sha256, ExitCode, PackageImage,
};

const MANIFEST_ENTRY: &str = "manifest.json";
const CARGO_ENTRY: &str = "cargo-artifacts.json";

#[derive(Serialize)]
struct ArchiveEvidence {
    bytes: u64,
    sha256: String,
}

fn write_archive(
    output: &Path,
    images: &[PackageImage<'_>],
    manifest_bytes: &[u8],
    selected_cargo_bytes: &[u8],
) -> Result<ArchiveEvidence, String> {
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| format!("Could not create the temporary ZIP ({error})"))?;
    let mut zip = ZipWriter::new(temp.as_file_mut());
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .last_modified_time(DateTime::default())
        .unix_permissions(0o644);

    for image in images {
        zip.start_file(&image.release.file, options)
            .map_err(|error| {
                format!("Could not start ZIP entry {} ({error})", image.release.file)
            })?;
        // Hash the same bytes sent to the ZIP. A mismatch leaves only a temporary file.
        copy_verified_package_image(image, &mut zip)?;
    }
    for (name, bytes) in [
        (MANIFEST_ENTRY, manifest_bytes),
        (CARGO_ENTRY, selected_cargo_bytes),
    ] {
        zip.start_file(name, options)
            .map_err(|error| format!("Could not start ZIP entry {name} ({error})"))?;
        zip.write_all(bytes)
            .map_err(|error| format!("Could not write ZIP entry {name} ({error})"))?;
    }
    let file = zip
        .finish()
        .map_err(|error| format!("Could not finish the ZIP ({error})"))?;
    file.sync_all()
        .and_then(|()| file.rewind())
        .map_err(|error| format!("Could not read back the completed ZIP ({error})"))?;
    let mut digest = Sha256::new();
    let bytes = io::copy(file, &mut digest)
        .map_err(|error| format!("Could not hash the completed ZIP ({error})"))?;
    temp.persist_noclobber(output).map_err(|error| {
        format!(
            "Could not save the ZIP without overwriting ({})",
            error.error
        )
    })?;
    Ok(ArchiveEvidence {
        bytes,
        sha256: format!("{:x}", digest.finalize()),
    })
}

pub(super) fn prepare_bundle(
    manifest_bytes: &[u8],
    manifest_sha256: &str,
    directory: &Path,
    cargo_metadata: &[u8],
    output: &Path,
) -> Result<ExitCode, String> {
    let manifest = read_bound_manifest(manifest_bytes, manifest_sha256)?;
    if sha256(cargo_metadata) != manifest.build.cargo_metadata_sha256 {
        return Err("Cargo metadata digest differs from the build proof".into());
    }
    let pending = blockers(&manifest)?;
    if !pending.is_empty() {
        return report_incomplete_package(&manifest, manifest_sha256, &pending);
    }

    let images = package_images(&manifest, directory)?;
    let records = images
        .iter()
        .map(|image| {
            json!({
                "target": image.release.target,
                "file": image.release.file,
                "cargo": image.cargo,
            })
        })
        .collect::<Vec<_>>();
    // The original metadata contains checkout paths. Ship the selected, relative records.
    let selected_cargo = serde_json::to_vec_pretty(&json!({
        "schema": "civ6-windows-selected-cargo/v1",
        "source_sha": manifest.build.source_sha,
        "source_tree": manifest.build.source_tree,
        "manifest_sha256": manifest_sha256,
        "cargo_metadata_sha256": manifest.build.cargo_metadata_sha256,
        "records": records,
    }))
    .map_err(|error| format!("Could not encode the selected Cargo metadata ({error})"))?;
    let evidence = write_archive(output, &images, manifest_bytes, &selected_cargo)?;
    print_json(&json!({
        "manifest_sha256": manifest_sha256,
        "artifact_coverage": manifest.artifact_coverage,
        "zip_entries": manifest.bundle.expected_entries,
        "zip": evidence,
    }))?;
    Ok(ExitCode::SUCCESS)
}
