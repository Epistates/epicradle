use epicradle_runtime::ipc::TcpDaemonOptions;

#[test]
fn daemon_options_debug_output_hides_the_auth_token() {
    let options = TcpDaemonOptions {
        auth_token: Some("tok-VALUE-12345".into()),
        ..TcpDaemonOptions::default()
    };
    let shown = format!("{options:?}");
    assert!(!shown.contains("tok-VALUE-12345"), "{shown}");
    assert!(shown.contains("<redacted>"));
}
