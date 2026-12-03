//! Stub: the port lands in the next commit.

pub fn report_status(_report_path: &str) -> Result<String, String> {
    unimplemented!()
}

pub fn commit_is_python_test_only(_paths: &[String]) -> bool {
    unimplemented!()
}

pub fn classify_commit_workstream(_paths: &[String]) -> &'static str {
    unimplemented!()
}
