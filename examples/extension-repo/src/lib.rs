use monte_core::build_info::ExtensionBuildInfo;

mod signals;
pub use signals::signal_registry;

/// Extension crate name and git commit stamped at build time by `build.rs`.
pub const EXTENSION_BUILD_INFO: ExtensionBuildInfo<'static> =
    ExtensionBuildInfo::new(env!("CARGO_PKG_NAME"), env!("EXTENSION_GIT_COMMIT"));
