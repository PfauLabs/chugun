use std::fmt;
use std::path::PathBuf;

use chugun_action::fallback::{Fallback, Policy};

/// A reason that chugun does not cache a rustc call.
#[derive(Debug)]
pub(crate) enum RustcPolicy {
    Unsupported(Unsupported),
    NestedWrapper,
    LoaderEnvironment(String),
    TargetNameViaSearchPath,
    ProcMacroNotAllowlisted { dylib: PathBuf, why: String },
    UnboundedLinkInput(String),
    ClippyDriverOutsideSysroot(PathBuf),
    ClippyCargoGroup,
    ClippySysrootOverride,
    ClippyEmptyConfDir,
    WorkspaceDriverMissing(PathBuf),
    MembershipUnknown,
    CargoFix,
}

#[derive(Debug)]
pub(crate) enum Unsupported {
    Flag(String),
    /// A call that asks rustc about itself or the target and compiles nothing.
    Probe(String),
    ZFlag(String),
    CodegenOption(String),
    StdinInput,
    InputCount(usize),
    NonUtf8Argument,
    MissingFlagValue(String),
    CrateType(Vec<String>),
    EmitKind(String),
    ExecutableEmit,
    NoDepInfo,
    /// A static library that is not in a `-L native` directory.
    StaticNativeLibrary,
    LinkSearchKind(String),
    NoCrateName,
    NoOutDir,
}

impl RustcPolicy {
    fn key(&self) -> String {
        match self {
            Self::Unsupported(Unsupported::Probe(_)) => "probe".into(),
            Self::Unsupported(u) => format!("unsupported-{}", u.key()),
            Self::NestedWrapper => "nested-wrapper".into(),
            Self::LoaderEnvironment(_) => "loader-environment".into(),
            Self::TargetNameViaSearchPath => "target-name-via-search-path".into(),
            Self::ProcMacroNotAllowlisted { .. } => "proc-macro-not-allowlisted".into(),
            Self::UnboundedLinkInput(_) => "unbounded-link-input".into(),
            Self::ClippyDriverOutsideSysroot(_) => "clippy-driver-outside-sysroot".into(),
            Self::ClippyCargoGroup => "clippy-cargo-group".into(),
            Self::ClippySysrootOverride => "clippy-sysroot-override".into(),
            Self::ClippyEmptyConfDir => "clippy-empty-conf-dir".into(),
            Self::MembershipUnknown => "membership-unknown".into(),
            Self::WorkspaceDriverMissing(_) => "workspace-driver-missing".into(),
            Self::CargoFix => "cargo-fix".into(),
        }
    }
}

impl Unsupported {
    fn key(&self) -> &'static str {
        match self {
            Self::Flag(_) => "flag",
            Self::Probe(_) => "probe",
            Self::ZFlag(_) => "z-flag",
            Self::CodegenOption(_) => "codegen-option",
            Self::StdinInput => "stdin",
            Self::InputCount(_) => "input-count",
            Self::NonUtf8Argument => "non-utf8",
            Self::MissingFlagValue(_) => "missing-value",
            Self::CrateType(_) => "crate-type",
            Self::EmitKind(_) => "emit",
            Self::ExecutableEmit => "executable-emit",
            Self::NoDepInfo => "no-dep-info",
            Self::StaticNativeLibrary => "static-native-library",
            Self::LinkSearchKind(_) => "link-search-kind",
            Self::NoCrateName => "no-crate-name",
            Self::NoOutDir => "no-out-dir",
        }
    }
}

impl From<RustcPolicy> for Fallback {
    fn from(p: RustcPolicy) -> Self {
        Self::CacheDisabled(Policy::new(p.key(), p.to_string()))
    }
}

impl From<Unsupported> for Fallback {
    fn from(u: Unsupported) -> Self {
        RustcPolicy::Unsupported(u).into()
    }
}

impl fmt::Display for RustcPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(u) => u.fmt(f),
            Self::NestedWrapper => f.write_str("nested wrapper"),
            Self::LoaderEnvironment(name) => write!(f, "loader environment variable {name}"),
            Self::TargetNameViaSearchPath => {
                f.write_str("target name may resolve through RUST_TARGET_PATH")
            }
            Self::ProcMacroNotAllowlisted { dylib, why } => {
                write!(
                    f,
                    "proc macro {} is not on the allowlist: {why}",
                    dylib.display()
                )
            }
            Self::UnboundedLinkInput(what) => {
                write!(f, "link input that chugun cannot bound: {what}")
            }
            Self::ClippyDriverOutsideSysroot(p) => {
                write!(f, "{} is not the clippy-driver of the sysroot", p.display())
            }
            Self::ClippyCargoGroup => f.write_str("a lint of the clippy cargo group is enabled"),
            Self::ClippySysrootOverride => {
                f.write_str("SYSROOT names another directory than the probed sysroot")
            }
            Self::ClippyEmptyConfDir => f.write_str("CLIPPY_CONF_DIR is set and empty"),
            Self::WorkspaceDriverMissing(p) => {
                write!(
                    f,
                    "the declared workspace driver {} is not built",
                    p.display()
                )
            }
            Self::MembershipUnknown => {
                f.write_str("Cargo did not say whether the package is a workspace member")
            }
            Self::CargoFix => f.write_str("cargo fix may rewrite the sources"),
        }
    }
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Flag(flag) => write!(f, "unsupported flag {flag}"),
            Self::Probe(flag) => write!(f, "probe {flag}"),
            Self::ZFlag(name) => write!(f, "unsupported -Z {name}"),
            Self::CodegenOption(name) => write!(f, "unsupported -C {name}"),
            Self::StdinInput => f.write_str("stdin input"),
            Self::InputCount(n) => write!(f, "{n} inputs"),
            Self::NonUtf8Argument => f.write_str("non-UTF-8 argument"),
            Self::MissingFlagValue(flag) => write!(f, "flag {flag} has no value"),
            Self::CrateType(types) => write!(f, "crate type {types:?}"),
            Self::EmitKind(kind) => write!(f, "emit {kind}"),
            Self::ExecutableEmit => f.write_str("executable without link output, or with metadata"),
            Self::NoDepInfo => f.write_str("no dep-info output"),
            Self::StaticNativeLibrary => f.write_str("static native library"),
            Self::LinkSearchKind(kind) => write!(f, "link search kind {kind:?}"),
            Self::NoCrateName => f.write_str("no crate name"),
            Self::NoOutDir => f.write_str("no --out-dir"),
        }
    }
}
