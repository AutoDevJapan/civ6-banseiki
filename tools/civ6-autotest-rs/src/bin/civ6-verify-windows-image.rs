#[path = "civ6-verify-windows-image/cargo_release.rs"]
mod cargo_release;
#[path = "civ6-verify-windows-image/pe_exports.rs"]
mod pe_exports;

use clap::{Parser, Subcommand};
use std::{
    fs::OpenOptions,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use pe_exports::ProductDll;

const COFF_HEADER_BYTES: usize = 20;
const PE32_PLUS_HEADER_BYTES: usize = 112;
const SECTION_HEADER_BYTES: usize = 40;
const MAX_IMAGE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_CARGO_LOG_BYTES: u64 = 16 * 1024 * 1024;
const MAX_RELEASE_RECEIPT_BYTES: u64 = 16 * 1024;

#[derive(Clone, Copy)]
enum ImageRole {
    Exe,
    Dll,
}

#[derive(Parser)]
#[command(about = "Inspect Windows x64 product images without loading them")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check that an image is an x64 PE executable.
    Exe { image: PathBuf },
    /// Check that an image is an x64 PE DLL.
    Dll { image: PathBuf },
    /// Check the hash and required PE exports of the bootstrap DLL without loading it.
    BootstrapDll {
        image: PathBuf,
        #[arg(long)]
        sha256: String,
    },
    /// Check the hash and required PE exports of the native bridge DLL without loading it.
    NativeBridgeDll {
        image: PathBuf,
        #[arg(long)]
        sha256: String,
    },
    /// Verify Cargo outputs against their build-time receipt and emit PE evidence.
    CargoExes {
        cargo_log: PathBuf,
        release_dir: PathBuf,
        #[arg(long)]
        receipt: PathBuf,
        #[arg(long)]
        receipt_sha256: String,
        #[arg(long)]
        package_input_dir: Option<PathBuf>,
    },
    /// Verify the saved package inputs and emit the build's product hashes.
    VerifiedPackageInputs {
        package_input_dir: PathBuf,
        #[arg(long)]
        receipt: PathBuf,
        #[arg(long)]
        receipt_sha256: String,
    },
    /// Save the build's Cargo and PE evidence in a new file and print its SHA-256.
    CaptureCargoExes {
        cargo_log: PathBuf,
        release_dir: PathBuf,
        receipt: PathBuf,
    },
}

fn bytes_at(bytes: &[u8], offset: usize, length: usize) -> Result<&[u8], &'static str> {
    let end = offset.checked_add(length).ok_or("PE offset overflow")?;
    bytes.get(offset..end).ok_or("truncated PE image")
}

fn u16_at(bytes: &[u8], offset: usize) -> Result<u16, &'static str> {
    let field = bytes_at(bytes, offset, 2)?;
    Ok(u16::from_le_bytes(field.try_into().unwrap()))
}

fn u32_at(bytes: &[u8], offset: usize) -> Result<u32, &'static str> {
    let field = bytes_at(bytes, offset, 4)?;
    Ok(u32::from_le_bytes(field.try_into().unwrap()))
}

struct PeLayout<'a> {
    optional: &'a [u8],
    sections: &'a [u8],
}

fn verify_pe_role(image: &[u8], role: ImageRole) -> Result<(), &'static str> {
    read_pe_layout(image, role).map(|_| ())
}

fn read_pe_layout(image: &[u8], role: ImageRole) -> Result<PeLayout<'_>, &'static str> {
    if bytes_at(image, 0, 2)? != b"MZ" {
        return Err("DOS signature is missing");
    }
    let pe_offset = u32_at(image, 0x3c)? as usize;
    if pe_offset < 0x40 {
        return Err("PE header overlaps the DOS header");
    }
    if bytes_at(image, pe_offset, 4)? != b"PE\0\0" {
        return Err("PE signature is missing");
    }
    let coff_offset = pe_offset + 4;
    let coff = bytes_at(image, coff_offset, COFF_HEADER_BYTES)?;
    if u16_at(coff, 0)? != 0x8664 {
        return Err("PE image is not Windows x64");
    }
    let characteristics = u16_at(coff, 18)?;
    if characteristics & 0x0002 == 0 {
        return Err("PE executable image characteristic is absent");
    }
    if (characteristics & 0x2000 != 0) != matches!(role, ImageRole::Dll) {
        return Err("PE executable/DLL kind differs from the expected role");
    }

    let optional_offset = coff_offset + COFF_HEADER_BYTES;
    let optional_length = u16_at(coff, 16)? as usize;
    let optional = bytes_at(image, optional_offset, optional_length)?;
    if optional_length < PE32_PLUS_HEADER_BYTES || u16_at(optional, 0)? != 0x20b {
        return Err("invalid PE32+ optional header");
    }
    let directories = u32_at(optional, 108)? as usize;
    if directories > (optional_length - PE32_PLUS_HEADER_BYTES) / 8 {
        return Err("PE data directories exceed the optional header");
    }

    let section_count = u16_at(coff, 2)? as usize;
    if !(1..=96).contains(&section_count) {
        return Err("invalid PE section count");
    }
    let section_offset = optional_offset + optional_length;
    let sections = bytes_at(image, section_offset, section_count * SECTION_HEADER_BYTES)?;
    let section_alignment = u32_at(optional, 32)?;
    let file_alignment = u32_at(optional, 36)?;
    let size_of_image = u32_at(optional, 56)?;
    let size_of_headers = u32_at(optional, 60)?;

    if !section_alignment.is_power_of_two() {
        return Err("invalid PE SectionAlignment");
    }
    const X64_PAGE: u32 = 0x1000;
    if !file_alignment.is_power_of_two()
        || file_alignment > 0x1_0000
        || file_alignment > section_alignment
        || (section_alignment < X64_PAGE && file_alignment != section_alignment)
        || (section_alignment >= X64_PAGE && file_alignment < 0x200)
    {
        return Err("invalid PE FileAlignment");
    }
    if size_of_image == 0 || !size_of_image.is_multiple_of(section_alignment) {
        return Err("invalid PE SizeOfImage");
    }
    if !size_of_headers.is_multiple_of(file_alignment)
        || (size_of_headers as usize) < section_offset + sections.len()
        || size_of_headers as usize > image.len()
        || size_of_headers > size_of_image
    {
        return Err("invalid PE SizeOfHeaders");
    }

    for section in sections.chunks_exact(SECTION_HEADER_BYTES) {
        let virtual_size = u32_at(section, 8)?;
        let address = u32_at(section, 12)?;
        let raw_size = u32_at(section, 16)?;
        let raw_offset = u32_at(section, 20)?;

        if address < size_of_headers
            || address >= size_of_image
            || !address.is_multiple_of(section_alignment)
            || address
                .checked_add(virtual_size.max(raw_size))
                .is_none_or(|end| end > size_of_image)
        {
            return Err("PE section lies outside its aligned image");
        }
        if raw_size != 0 {
            bytes_at(image, raw_offset as usize, raw_size as usize)?;
            if raw_offset < size_of_headers
                || !raw_offset.is_multiple_of(file_alignment)
                || !raw_size.is_multiple_of(file_alignment)
                || (section_alignment < X64_PAGE && raw_offset != address)
            {
                return Err("PE section raw data is misaligned");
            }
        }
    }
    Ok(PeLayout { optional, sections })
}

fn read_file(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1); // FILE_SHARE_READ
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(io::Error::other(format!(
            "expected a file of at most {} MiB",
            limit / (1024 * 1024)
        )));
    }

    let mut image = Vec::new();
    file.take(limit + 1).read_to_end(&mut image)?;
    if image.len() as u64 != metadata.len() {
        return Err(io::Error::other("file length changed while reading"));
    }
    Ok(image)
}

fn verify_file(path: &Path, role: ImageRole) -> io::Result<()> {
    let image = read_file(path, MAX_IMAGE_BYTES)?;
    verify_pe_role(&image, role).map_err(io::Error::other)
}

fn verify_product_dll(path: &Path, sha256: &str, role: ProductDll) -> io::Result<()> {
    let image = read_file(path, MAX_IMAGE_BYTES)?;
    let evidence = pe_exports::verify_dll(&image, sha256, role).map_err(io::Error::other)?;
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, &evidence)?;
    writeln!(stdout)
}

fn main() -> ExitCode {
    let result = match Args::parse().command {
        Command::Exe { image } => verify_file(&image, ImageRole::Exe),
        Command::Dll { image } => verify_file(&image, ImageRole::Dll),
        Command::BootstrapDll { image, sha256 } => {
            verify_product_dll(&image, &sha256, ProductDll::Bootstrap)
        }
        Command::NativeBridgeDll { image, sha256 } => {
            verify_product_dll(&image, &sha256, ProductDll::NativeBridge)
        }
        Command::CargoExes {
            cargo_log,
            release_dir,
            receipt,
            receipt_sha256,
            package_input_dir,
        } => verify_cargo_exes(
            &cargo_log,
            &release_dir,
            &receipt,
            &receipt_sha256,
            package_input_dir.as_deref(),
        ),
        Command::VerifiedPackageInputs {
            package_input_dir,
            receipt,
            receipt_sha256,
        } => verified_package_inputs(&package_input_dir, &receipt, &receipt_sha256),
        Command::CaptureCargoExes {
            cargo_log,
            release_dir,
            receipt,
        } => capture_cargo_exes(&cargo_log, &release_dir, &receipt),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn inspect_cargo_exes(
    log: &Path,
    release_dir: &Path,
) -> io::Result<cargo_release::InspectedRelease> {
    let messages = read_file(log, MAX_CARGO_LOG_BYTES)?;
    cargo_release::inspect(
        &std::env::current_dir()?,
        &std::path::absolute(release_dir)?,
        &messages,
    )
    .map_err(io::Error::other)
}

fn capture_cargo_exes(log: &Path, release_dir: &Path, receipt: &Path) -> io::Result<()> {
    let evidence = inspect_cargo_exes(log, release_dir)?.evidence();
    let bytes = serde_json::to_vec(&evidence)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(receipt)?;
    file.write_all(&bytes)?;
    println!("{}", cargo_release::sha256(&bytes));
    Ok(())
}

fn expected_release(receipt: &Path, sha256: &str) -> io::Result<cargo_release::ReleaseEvidence> {
    let bytes = read_file(receipt, MAX_RELEASE_RECEIPT_BYTES)?;
    cargo_release::read_receipt(&bytes, sha256).map_err(io::Error::other)
}

fn print_release_evidence(evidence: &cargo_release::ReleaseEvidence) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, evidence)?;
    writeln!(stdout)
}

fn verify_cargo_exes(
    log: &Path,
    release_dir: &Path,
    receipt: &Path,
    receipt_sha256: &str,
    package_input_dir: Option<&Path>,
) -> io::Result<()> {
    let expected = expected_release(receipt, receipt_sha256)?;
    let observed = inspect_cargo_exes(log, release_dir)?;
    let evidence = observed
        .verify_and_stage(&expected, package_input_dir)
        .map_err(io::Error::other)?;
    print_release_evidence(&evidence)
}

fn verified_package_inputs(
    input_dir: &Path,
    receipt: &Path,
    receipt_sha256: &str,
) -> io::Result<()> {
    let expected = expected_release(receipt, receipt_sha256)?;
    let observed =
        cargo_release::read_package_inputs(input_dir, &expected).map_err(io::Error::other)?;
    print_release_evidence(&observed.evidence())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn put_u16(image: &mut [u8], offset: usize, value: u16) {
        image[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    pub(super) fn put_u32(image: &mut [u8], offset: usize, value: u32) {
        image[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    pub(super) fn image(role: ImageRole) -> Vec<u8> {
        let mut image = vec![0; 0x400];
        image[..2].copy_from_slice(b"MZ");
        put_u32(&mut image, 0x3c, 0x80);
        image[0x80..0x84].copy_from_slice(b"PE\0\0");
        put_u16(&mut image, 0x84, 0x8664);
        put_u16(&mut image, 0x86, 1);
        put_u16(&mut image, 0x94, 0xf0);
        let characteristics = match role {
            ImageRole::Exe => 0x0022,
            ImageRole::Dll => 0x2022,
        };
        put_u16(&mut image, 0x96, characteristics);
        put_u16(&mut image, 0x98, 0x20b);
        put_u32(&mut image, 0x98 + 32, 0x1000);
        put_u32(&mut image, 0x98 + 36, 0x200);
        put_u32(&mut image, 0x98 + 56, 0x2000);
        put_u32(&mut image, 0x98 + 60, 0x200);
        put_u32(&mut image, 0x188 + 8, 0x180);
        put_u32(&mut image, 0x188 + 12, 0x1000);
        put_u32(&mut image, 0x98 + 108, 16);
        put_u32(&mut image, 0x188 + 16, 0x200);
        put_u32(&mut image, 0x188 + 20, 0x200);
        image
    }

    #[test]
    fn cargo_verification_requires_the_build_receipt_and_its_held_digest() {
        assert!(Args::try_parse_from(["verify", "cargo-exes", "cargo.jsonl", "release"]).is_err());
        assert!(Args::try_parse_from([
            "verify",
            "cargo-exes",
            "cargo.jsonl",
            "release",
            "--receipt",
            "receipt.json",
        ])
        .is_err());
    }

    #[test]
    fn requires_nonzero_aligned_image_headers() {
        for (field, invalid, reason) in [
            (32, 0, "invalid PE SectionAlignment"),
            (36, 0, "invalid PE FileAlignment"),
            (56, 0, "invalid PE SizeOfImage"),
            (56, 0x2001, "invalid PE SizeOfImage"),
            (60, 0x100, "invalid PE SizeOfHeaders"),
        ] {
            let mut bytes = image(ImageRole::Exe);
            put_u32(&mut bytes, 0x98 + field, invalid);
            assert_eq!(verify_pe_role(&bytes, ImageRole::Exe), Err(reason));
        }

        let mut bytes = image(ImageRole::Exe);
        put_u32(&mut bytes, 0x188 + 8, 0x2000);
        assert_eq!(
            verify_pe_role(&bytes, ImageRole::Exe),
            Err("PE section lies outside its aligned image")
        );
    }

    #[test]
    fn accepts_x64_pe32_plus_exe_and_dll() {
        for role in [ImageRole::Exe, ImageRole::Dll] {
            assert_eq!(verify_pe_role(&image(role), role), Ok(()));
        }
    }

    #[test]
    fn rejects_exe_and_dll_role_mismatch() {
        for (actual, expected) in [
            (ImageRole::Exe, ImageRole::Dll),
            (ImageRole::Dll, ImageRole::Exe),
        ] {
            assert_eq!(
                verify_pe_role(&image(actual), expected),
                Err("PE executable/DLL kind differs from the expected role")
            );
        }
    }

    #[test]
    fn requires_executable_image_flag_for_exe_and_dll() {
        for (role, flags) in [(ImageRole::Exe, 0x0020), (ImageRole::Dll, 0x2020)] {
            let mut bytes = image(role);
            put_u16(&mut bytes, 0x96, flags);
            assert_eq!(
                verify_pe_role(&bytes, role),
                Err("PE executable image characteristic is absent")
            );
        }
    }

    #[test]
    fn rejects_wrong_machine_and_optional_header_format() {
        let mut bytes = image(ImageRole::Exe);
        put_u16(&mut bytes, 0x84, 0x014c);
        assert_eq!(
            verify_pe_role(&bytes, ImageRole::Exe),
            Err("PE image is not Windows x64")
        );
        put_u16(&mut bytes, 0x84, 0x8664);
        put_u16(&mut bytes, 0x98, 0x10b);
        assert_eq!(
            verify_pe_role(&bytes, ImageRole::Exe),
            Err("invalid PE32+ optional header")
        );
    }

    #[test]
    fn rejects_non_pe_image_and_truncated_headers() {
        let mut bytes = image(ImageRole::Exe);
        bytes[0x80] = 0;
        assert_eq!(
            verify_pe_role(&bytes, ImageRole::Exe),
            Err("PE signature is missing")
        );
        bytes[0x80] = b'P';
        for length in [0x3f, 0x90, 0x189] {
            assert_eq!(
                verify_pe_role(&bytes[..length], ImageRole::Exe),
                Err("truncated PE image")
            );
        }
    }

    #[test]
    fn rejects_sections_and_directories_that_do_not_fit() {
        let mut bytes = image(ImageRole::Dll);
        put_u32(&mut bytes, 0x98 + 108, 17);
        assert_eq!(
            verify_pe_role(&bytes, ImageRole::Dll),
            Err("PE data directories exceed the optional header")
        );
        put_u32(&mut bytes, 0x98 + 108, 16);
        put_u32(&mut bytes, 0x188 + 20, u32::MAX);
        assert_eq!(
            verify_pe_role(&bytes, ImageRole::Dll),
            Err("truncated PE image")
        );
    }
}
