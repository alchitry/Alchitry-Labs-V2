mod acf_hover;
mod alp;
mod code_actions;
mod code_actions_acf;
mod code_actions_lucid;
mod code_actions_sv;
mod completion;
mod debug_config;
mod diagnostics;
mod hierarchy;
mod hls_schedule;
mod hover;
mod project_ops;
mod python;
mod sv_state;
mod symbols;
mod testbench;
mod version;
mod workspace;
mod xci;

pub use alchitry_constraints as constraints;
pub use alchitry_constraints::{
    ConstraintFormat, default_bitstream_xdc, default_board_bitstream_xdc,
};
pub use alp::{IP_PART_MISMATCH, IpCoreInfo, ProjectFileInfo, ProjectInfo, UNSUPPORTED_VERSION};
pub use code_actions::{CodeActionKind, WorkspaceCodeAction};
pub use completion::{CompletionKind, WorkspaceCompletion};
pub use debug_config::{
    CAP_DECIMATION, CAP_FLEX_BYTE, CAP_FLEX_POW2, CAP_HOLDOFF, CAP_INLINE_TRIG, CAP_PRETRIGGER,
    CAP_RLE_BYTE_STREAM, CAP_RLE_DELTA, CAP_RLE_WORD, CAP_STREAMING, DebugConfig, DebugManifest,
    DebugProbeDomain, DebugProbeSignal, DebugRleMode, DebugTransportChoice, DebuggerFeatures,
    DebuggerGeometry, DebuggerResourceEstimate, FlexibleBufferMode, ManifestSignal,
    estimate_capture_bram_x2, estimate_debugger_resources,
};
pub use hierarchy::{
    DesignHierarchy, HierarchyLocation, HierarchyModuleOrigin, HierarchyNode, HierarchySignal,
};
pub use hls_schedule::{WorkspaceInlayHint, format_schedule_markdown};
pub use hover::{HoverDeclaration, WorkspaceHover};
pub use lucid_sv::{PreviewModule, PreviewParam, PreviewTranslation};
pub use project_ops::{
    CONSTRAINT_DIR, CORES_DIR, ImportConflictPolicy, ImportFileCategory, ImportFileKind,
    ImportFileOptions, ImportPlan, ImportPlanEntry, ImportedFileDisposition, ImportedProjectFile,
    IpCoreScan, NewFileKind, SOURCE_DIR, TEST_DIR, add_project_components,
    copy_component_to_project, create_project_file, delete_project_file, delete_project_ip_core,
    import_project_file, import_project_files, plan_project_file_imports, register_project_file,
    rename_project_file, save_project_as, set_project_bitstream_xdc, set_project_board,
    set_project_top, sync_project_ip_cores, upgrade_project, upgrade_project_and_read,
};
pub use python::{PythonChecker, PythonCompletion, PythonSource};
pub use sv_adapter::{
    SvBracketKind, SvBracketToken, SvComponentParam, SvComponentPort, SvComponentPortDirection,
    SvComponentSignature, SvDiagnosticFix, SvFormatOptions, SvHighlightToken, SvLocalKind,
    SvLocalProbeKind, SvProbeHit, SvProbeSite, SvSignalInfo, SvSignalKind, SvSource, SvTextEdit,
    SvWaveformDecl, SvWaveformEnum, SvWaveformInstance, SvWaveformModuleInfo, extract_module_names,
    extract_sv_component_signature, extract_sv_module_signals, extract_sv_waveform_index,
    resolve_sv_probe_at_offset, sv_bracket_tokens, sv_fold_ranges, sv_highlight_tokens,
};
pub use sv_state::warm_primitive_sv_cache;
pub use symbols::{SymbolKey, SymbolOccurrence};
pub use testbench::{
    ModuleDeclaration, ModuleParameter, ModulePort, PortDirection, find_sv_module_declaration,
    module_declaration_from_sv, module_declarations, module_declarations_with_sv_context,
    python_testbench_template, system_verilog_testbench_template,
};
pub use version::{ProjectVersion, ProjectVersionError, check_project_version};
pub use workspace::{
    BuildInputs, FileRole, Language, RenameTarget, SimInterface, Workspace, WorkspaceFile,
};
