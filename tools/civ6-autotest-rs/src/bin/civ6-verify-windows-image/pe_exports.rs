use std::collections::BTreeMap;

use civ6_autotest_rs::product_exports::{
    ExportKind, PeExport, BOOTSTRAP_DLL_NAME, BOOTSTRAP_EXPORTS, NATIVE_BRIDGE_DLL_NAME,
    NATIVE_BRIDGE_EXPORTS,
};
use serde::Serialize;

use super::{
    bytes_at, cargo_release::sha256, read_pe_layout, u16_at, u32_at, ImageRole,
    SECTION_HEADER_BYTES,
};

const DIRECTORY_BYTES: usize = 40;
const MAX_EXPORTS: usize = 1 << 16;
const SECTION_EXECUTABLE: u32 = 0x2000_0000;
const X64_DATA_BYTES: u32 = 8;

#[derive(Clone, Copy)]
pub(super) enum ProductDll {
    Bootstrap,
    NativeBridge,
}

#[derive(Debug, Serialize)]
pub(super) struct DllEvidence {
    bytes: usize,
    sha256: String,
    pe_exports: Vec<PeExport>,
}

struct MappedSection<'a> {
    raw: &'a [u8],
    virtual_remaining: u32,
    executable: bool,
}

struct ExportImage<'a> {
    image: &'a [u8],
    sections: &'a [u8],
}

impl<'a> ExportImage<'a> {
    fn locate(&self, rva: u32) -> Result<MappedSection<'a>, &'static str> {
        let mut result = None;
        for header in self.sections.chunks_exact(SECTION_HEADER_BYTES) {
            let virtual_size = u32_at(header, 8)?;
            let virtual_base = u32_at(header, 12)?;
            let raw_size = u32_at(header, 16)?;
            let extent = virtual_size.max(raw_size);
            let Some(offset) = rva
                .checked_sub(virtual_base)
                .filter(|offset| *offset < extent)
            else {
                continue;
            };
            if result.is_some() {
                return Err("PE export RVA maps to overlapping sections");
            }
            let raw = if offset < raw_size {
                let raw_section =
                    bytes_at(self.image, u32_at(header, 20)? as usize, raw_size as usize)?;
                &raw_section[offset as usize..]
            } else {
                &[]
            };
            result = Some(MappedSection {
                raw,
                virtual_remaining: extent - offset,
                executable: u32_at(header, 36)? & SECTION_EXECUTABLE != 0,
            });
        }
        result.ok_or("PE export RVA is outside the image sections")
    }

    fn table(&self, rva: u32, length: usize) -> Result<&'a [u8], &'static str> {
        self.locate(rva)?
            .raw
            .get(..length)
            .ok_or("PE export range is not backed by file bytes")
    }
}

fn required_exports(
    image: &[u8],
    module: &str,
    exports: &[(&str, ExportKind)],
) -> Result<Vec<PeExport>, String> {
    let layout = read_pe_layout(image, ImageRole::Dll)?;
    if u32_at(layout.optional, 108)? == 0 {
        return Err("PE export directory is missing".into());
    }
    let start = u32_at(layout.optional, 112)?;
    let size = u32_at(layout.optional, 116)?;
    if start == 0 || size < DIRECTORY_BYTES as u32 {
        return Err("Invalid PE export directory".into());
    }
    let end = start
        .checked_add(size)
        .ok_or("PE export directory range overflows")?;
    let pe = ExportImage {
        image,
        sections: layout.sections,
    };
    let directory = pe.table(start, size as usize)?;
    let name_rva = u32_at(directory, 12)?;
    let name = pe.locate(name_rva)?.raw;
    if !name.starts_with(module.as_bytes()) || name.get(module.len()) != Some(&0) {
        return Err("PE export module name differs from the expected DLL name".into());
    }
    let function_count = u32_at(directory, 20)? as usize;
    let name_count = u32_at(directory, 24)? as usize;
    if !(1..=MAX_EXPORTS).contains(&function_count) || !(1..=MAX_EXPORTS).contains(&name_count) {
        return Err("Invalid PE export table counts".into());
    }

    let functions = pe.table(u32_at(directory, 28)?, function_count * 4)?;
    let names = pe.table(u32_at(directory, 32)?, name_count * 4)?;
    let ordinals = pe.table(u32_at(directory, 36)?, name_count * 2)?;
    let mut required = BTreeMap::new();
    for index in 0..name_count {
        let ordinal = u16_at(ordinals, index * 2)? as usize;
        if ordinal >= function_count {
            return Err("PE export ordinal is out of range".into());
        }
        let location = pe.locate(u32_at(names, index * 4)?)?;
        let name_length = location
            .raw
            .iter()
            .take(256)
            .position(|byte| *byte == 0)
            .ok_or("PE export name is not terminated within its file-backed range")?;
        let name = std::str::from_utf8(&location.raw[..name_length])
            .map_err(|_| "Invalid PE export name")?;
        if exports.iter().any(|(expected, _)| *expected == name) {
            let rva = u32_at(functions, ordinal * 4)?;
            if required.insert(name, rva).is_some() {
                return Err(format!("Duplicate required export {name}"));
            }
        }
    }

    exports
        .iter()
        .map(|(name, kind)| {
            let &rva = required
                .get(name)
                .ok_or_else(|| format!("Missing required export {name}"))?;
            if rva == 0 || (start..end).contains(&rva) {
                return Err(format!("Required export {name} is missing or forwarded"));
            }
            let section = pe.locate(rva)?;
            let valid = match kind {
                ExportKind::Function => section.executable && !section.raw.is_empty(),
                ExportKind::Data => {
                    !section.executable && section.virtual_remaining >= X64_DATA_BYTES
                }
            };
            if !valid {
                return Err(format!(
                    "Required export {name} has the wrong code/data kind or backing"
                ));
            }
            Ok(PeExport {
                name: (*name).into(),
                kind: *kind,
                rva,
            })
        })
        .collect()
}

pub(super) fn verify_dll(
    image: &[u8],
    expected_sha256: &str,
    role: ProductDll,
) -> Result<DllEvidence, String> {
    let (description, module, exports) = match role {
        ProductDll::Bootstrap => ("Bootstrap DLL", BOOTSTRAP_DLL_NAME, BOOTSTRAP_EXPORTS),
        ProductDll::NativeBridge => (
            "Native bridge DLL",
            NATIVE_BRIDGE_DLL_NAME,
            NATIVE_BRIDGE_EXPORTS,
        ),
    };
    if expected_sha256.len() != 64
        || !expected_sha256
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err("Expected SHA-256 must contain 64 lowercase hexadecimal digits".into());
    }
    let sha256 = sha256(image);
    if sha256 != expected_sha256 {
        return Err(format!("{description} differs from the expected SHA-256"));
    }
    let pe_exports = required_exports(image, module, exports)?;
    Ok(DllEvidence {
        bytes: image.len(),
        sha256,
        pe_exports,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{image, put_u16, put_u32};

    const OPTION: usize = 0x98;
    const SECTIONS: usize = 0x188;
    const DIRECTORY: usize = 0x400;
    const ADDRESS_TABLE: usize = 0x440;
    const NAME_TABLE: usize = 0x460;
    const ORDINALS: usize = 0x480;
    const FIRST_NAME: usize = 0x490;
    const MODULE_NAME: usize = 0x580;
    const EXPORT_RVAS: [u32; 5] = [0x1000, 0x1010, 0x3000, 0x3008, 0x3010];

    fn fixture() -> Vec<u8> {
        let exports = BOOTSTRAP_EXPORTS
            .iter()
            .zip(EXPORT_RVAS)
            .map(|((name, _), rva)| (*name, rva))
            .collect::<Vec<_>>();
        export_fixture("civ6_bootstrap_rs.dll", &exports)
    }

    fn export_fixture(module: &str, exports: &[(&str, u32)]) -> Vec<u8> {
        let mut bytes = image(ImageRole::Dll);
        bytes.resize(0x800, 0);
        put_u16(&mut bytes, 0x86, 3);
        put_u32(&mut bytes, OPTION + 56, 0x4000);
        put_u32(&mut bytes, OPTION + 112, 0x2000);
        put_u32(&mut bytes, OPTION + 116, 0x1c0);
        for (index, (rva, file, flags)) in [
            (0x1000, 0x200, 0x6000_0020),
            (0x2000, 0x400, 0x4000_0040),
            (0x3000, 0x600, 0xc000_0040),
        ]
        .into_iter()
        .enumerate()
        {
            let section = SECTIONS + index * 40;
            put_u32(&mut bytes, section + 8, 0x200);
            put_u32(&mut bytes, section + 12, rva);
            put_u32(&mut bytes, section + 16, 0x200);
            put_u32(&mut bytes, section + 20, file);
            put_u32(&mut bytes, section + 36, flags);
        }

        let module_name = module.as_bytes();
        bytes[MODULE_NAME..MODULE_NAME + module_name.len()].copy_from_slice(module_name);
        put_u32(
            &mut bytes,
            DIRECTORY + 12,
            0x2000 + (MODULE_NAME - DIRECTORY) as u32,
        );

        let export_count = exports.len() as u32;
        put_u32(&mut bytes, DIRECTORY + 20, export_count);
        put_u32(&mut bytes, DIRECTORY + 24, export_count);
        put_u32(&mut bytes, DIRECTORY + 28, 0x2040);
        put_u32(&mut bytes, DIRECTORY + 32, 0x2060);
        put_u32(&mut bytes, DIRECTORY + 36, 0x2080);
        let mut name_offset = FIRST_NAME;
        for (index, &(name, target)) in exports.iter().enumerate() {
            put_u32(&mut bytes, ADDRESS_TABLE + index * 4, target);
            put_u32(
                &mut bytes,
                NAME_TABLE + index * 4,
                0x2000 + (name_offset - DIRECTORY) as u32,
            );
            put_u16(&mut bytes, ORDINALS + index * 2, index as u16);
            bytes[name_offset..name_offset + name.len()].copy_from_slice(name.as_bytes());
            name_offset += name.len() + 1;
        }
        bytes
    }

    fn inspect(bytes: &[u8]) -> Result<DllEvidence, String> {
        verify_dll(bytes, &sha256(bytes), ProductDll::Bootstrap)
    }

    #[test]
    fn bootstrap_evidence_matches_the_expected_names_kinds_and_image_digest() {
        let bytes = fixture();
        let evidence = inspect(&bytes).unwrap();
        assert_eq!(evidence.bytes, bytes.len());
        assert_eq!(evidence.sha256, sha256(&bytes));
        let expected = BOOTSTRAP_EXPORTS
            .iter()
            .zip(EXPORT_RVAS)
            .map(|((name, kind), rva)| PeExport {
                name: (*name).into(),
                kind: *kind,
                rva,
            })
            .collect::<Vec<_>>();
        assert_eq!(evidence.pe_exports, expected);
    }

    #[test]
    fn bootstrap_requires_its_embedded_module_name_even_when_all_exports_match() {
        let mut bytes = fixture();
        let wrong_name = b"civ6_native_bridge_rs.dll";
        bytes[MODULE_NAME..MODULE_NAME + wrong_name.len()].copy_from_slice(wrong_name);
        let error = verify_dll(&bytes, &sha256(&bytes), ProductDll::Bootstrap).unwrap_err();
        assert_eq!(
            error,
            "PE export module name differs from the expected DLL name"
        );
    }

    #[test]
    fn bootstrap_requires_the_held_sha256() {
        let bytes = fixture();
        assert_eq!(
            verify_dll(&bytes, "not a SHA-256", ProductDll::Bootstrap).unwrap_err(),
            "Expected SHA-256 must contain 64 lowercase hexadecimal digits"
        );
        assert_eq!(
            verify_dll(&bytes, &"0".repeat(64), ProductDll::Bootstrap).unwrap_err(),
            "Bootstrap DLL differs from the expected SHA-256"
        );
    }

    #[test]
    fn bootstrap_requires_a_windows_x64_dll() {
        let bytes = image(ImageRole::Exe);
        assert_eq!(
            inspect(&bytes).unwrap_err(),
            "PE executable/DLL kind differs from the expected role"
        );
    }

    #[test]
    fn bootstrap_rejects_a_missing_or_misnamed_export() {
        let mut bytes = fixture();
        bytes[FIRST_NAME] = b'r';
        let error = inspect(&bytes).unwrap_err();
        assert!(
            error.contains("Missing required export RustBridgeBootstrapPrepare"),
            "{error}"
        );
    }

    #[test]
    fn bootstrap_rejects_the_wrong_function_or_data_section() {
        for (index, rva, name) in [
            (0, 0x3000, "RustBridgeBootstrapPrepare"),
            (2, 0x1000, "BOOTSTRAP_TRACE_POINTER"),
        ] {
            let mut bytes = fixture();
            put_u32(&mut bytes, ADDRESS_TABLE + index * 4, rva);
            let error = inspect(&bytes).unwrap_err();
            assert!(error.contains(name) && error.contains("kind"), "{error}");
        }
    }

    #[test]
    fn bootstrap_rejects_forwarders_and_invalid_name_ordinals() {
        let mut bytes = fixture();
        put_u32(&mut bytes, ADDRESS_TABLE, 0x20f0);
        let error = inspect(&bytes).unwrap_err();
        assert!(error.contains("forwarded"), "{error}");

        let mut bytes = fixture();
        put_u16(&mut bytes, ORDINALS, u16::MAX);
        assert_eq!(
            inspect(&bytes).unwrap_err(),
            "PE export ordinal is out of range"
        );
    }

    #[test]
    fn bootstrap_rejects_an_unbacked_export_directory() {
        let mut bytes = fixture();
        put_u32(&mut bytes, OPTION + 116, 0x400);
        assert_eq!(
            inspect(&bytes).unwrap_err(),
            "PE export range is not backed by file bytes"
        );
    }

    const BRIDGE_EXPECTED: [(&str, ExportKind, u32); 8] = [
        ("BridgeRuntimeInstall", ExportKind::Function, 0x1000),
        ("BridgeRuntimeClose", ExportKind::Function, 0x1010),
        ("BridgeRuntimeRebuild", ExportKind::Function, 0x1020),
        ("BridgeRuntimeStopObservation", ExportKind::Function, 0x1030),
        // The saved Windows artifact puts this symbol in the zero-filled tail of .data.
        ("BRIDGE_RUNTIME_PROPERTY_LOG", ExportKind::Data, 0x3250),
        (
            "BRIDGE_RUNTIME_NATIVE_FRAME_TRACE",
            ExportKind::Data,
            0x3010,
        ),
        ("BRIDGE_RUNTIME_NATIVE_CENSUS", ExportKind::Data, 0x3008),
        (
            "BRIDGE_RUNTIME_NATIVE_CENSUS_SIZE",
            ExportKind::Data,
            0x3018,
        ),
    ];

    fn bridge_fixture() -> Vec<u8> {
        let mut bytes = export_fixture(
            "civ6_native_bridge_rs.dll",
            &BRIDGE_EXPECTED.map(|(name, _, rva)| (name, rva)),
        );
        put_u32(&mut bytes, SECTIONS + 2 * SECTION_HEADER_BYTES + 8, 0x400);
        bytes
    }

    #[test]
    fn native_bridge_evidence_records_all_required_exports_including_zero_filled_data() {
        let bytes = bridge_fixture();
        let held = sha256(&bytes);
        let evidence = verify_dll(&bytes, &held, ProductDll::NativeBridge).unwrap();
        assert_eq!(evidence.bytes, bytes.len());
        assert_eq!(evidence.sha256, held);
        let actual = evidence
            .pe_exports
            .iter()
            .map(|entry| (entry.name.as_str(), entry.kind, entry.rva))
            .collect::<Vec<_>>();
        assert_eq!(actual, BRIDGE_EXPECTED);
    }

    #[test]
    fn native_bridge_and_bootstrap_exports_are_not_interchangeable() {
        let bootstrap = fixture();
        let error =
            verify_dll(&bootstrap, &sha256(&bootstrap), ProductDll::NativeBridge).unwrap_err();
        assert_eq!(
            error,
            "PE export module name differs from the expected DLL name"
        );

        let bridge = bridge_fixture();
        let error = verify_dll(&bridge, &sha256(&bridge), ProductDll::Bootstrap).unwrap_err();
        assert_eq!(
            error,
            "PE export module name differs from the expected DLL name"
        );
    }

    #[test]
    fn native_bridge_zero_filled_data_must_fit_the_section() {
        let mut bytes = bridge_fixture();
        let slot = BRIDGE_EXPECTED
            .iter()
            .position(|(name, _, _)| *name == "BRIDGE_RUNTIME_PROPERTY_LOG")
            .unwrap();
        put_u32(&mut bytes, ADDRESS_TABLE + slot * 4, 0x33fc);
        let error = verify_dll(&bytes, &sha256(&bytes), ProductDll::NativeBridge).unwrap_err();
        assert_eq!(
            error,
            "Required export BRIDGE_RUNTIME_PROPERTY_LOG has the wrong code/data kind or backing"
        );
    }
}
