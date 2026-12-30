use super::*;

#[test]
fn partial_report_distinguishes_background_launch_from_success() -> Result<()> {
    let mut progress = Progress::default();
    let dir = tempfile::tempdir()?;
    let ws = Workspace::new(dir.path())?;
    let call = Call {
        name: "bash".into(),
        id: "1".into(),
        args: json!({"command":"make test","background":true}),
    };
    let result = ToolResult::from_call(&call, Ok("Started background shell #3.".into()));
    progress.record(&ws, &call, &result);
    let report = progress.summary("interrupted".into());
    assert!(
        report.contains("make test") && report.contains("started"),
        "{report}"
    );
    assert!(!report.contains("succeeded"));
    Ok(())
}
