//! Native workbench discovery and immutable, build-indexed public UI assets.
mod workbenches;
pub(super) use workbenches::workbenches;

pub(super) fn get(path: &str) -> Option<(&'static str, &'static [u8], &'static str)> {
    let path = if path == "/admin/" { "/admin/index.html" } else { path };
    include!(concat!(env!("OUT_DIR"), "/manager_assets.rs"))
}
