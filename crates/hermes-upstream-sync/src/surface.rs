//! Stub: the port lands in the next commit.

use std::collections::BTreeMap;

use hermes_py::Py;

pub struct CliSurface {
    pub top_level: Vec<String>,
    pub actions: BTreeMap<String, Vec<String>>,
}

pub fn rust_fn_block<'a>(_source: &'a str, _fn_name: &str) -> Option<&'a str> {
    unimplemented!()
}

pub fn extract_actions_from_rust_fn(_source: &str, _fn_name: &str) -> Vec<String> {
    unimplemented!()
}

pub fn extract_top_level_cli_commands(_cli_source: &str) -> Vec<String> {
    unimplemented!()
}

pub fn compute_cli_surface_drift(_local: &CliSurface, _upstream: &CliSurface) -> Py {
    unimplemented!()
}
