//! PE export evidence shared by the Windows verifier and the release manifest.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeExport {
    pub name: String,
    pub kind: ExportKind,
    pub rva: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportKind {
    Function,
    Data,
}

pub const BOOTSTRAP_DLL_NAME: &str = "civ6_bootstrap_rs.dll";
pub const NATIVE_BRIDGE_DLL_NAME: &str = "civ6_native_bridge_rs.dll";

pub const BOOTSTRAP_EXPORTS: &[(&str, ExportKind)] = &[
    ("RustBridgeBootstrapPrepare", ExportKind::Function),
    ("RustBridgeBootstrapStopObservation", ExportKind::Function),
    ("BOOTSTRAP_TRACE_POINTER", ExportKind::Data),
    ("BOOTSTRAP_PREPARE_DIAGNOSTIC_POINTER", ExportKind::Data),
    ("BOOTSTRAP_PREPARE_DIAGNOSTIC_SIZE", ExportKind::Data),
];

pub const NATIVE_BRIDGE_EXPORTS: &[(&str, ExportKind)] = &[
    ("BridgeRuntimeInstall", ExportKind::Function),
    ("BridgeRuntimeClose", ExportKind::Function),
    ("BridgeRuntimeRebuild", ExportKind::Function),
    ("BridgeRuntimeStopObservation", ExportKind::Function),
    ("BRIDGE_RUNTIME_PROPERTY_LOG", ExportKind::Data),
    ("BRIDGE_RUNTIME_NATIVE_FRAME_TRACE", ExportKind::Data),
    ("BRIDGE_RUNTIME_NATIVE_CENSUS", ExportKind::Data),
    ("BRIDGE_RUNTIME_NATIVE_CENSUS_SIZE", ExportKind::Data),
];
