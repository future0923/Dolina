//! The composed desktop executable enters its real automation runner without
//! opening a window. Neither the project nor the profile outlive the test.
use peregrine::CommandFixture;
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

#[test]
#[ignore = "requires an explicitly built and fingerprinted local service package"]
fn runner_recovers_a_lost_reply_and_an_unstarted_slot() {
    static SERVICE: peregrine_plugin_sdk::commands::Registration =
        native_jobs::registration(&[env!("QUEUE_CHECK_FINGERPRINT")]);
    let package =
        std::env::var_os("QUEUE_CHECK_PACKAGE").expect("provide the reviewed service package");
    let fixture = CommandFixture::reserve(
        &SERVICE,
        Path::new(&package),
        "check",
        &[json!({"limit":5}), json!({"limit":2})],
    )
    .unwrap();
    let accepted = fixture.lose_reply(0).unwrap();
    let root = fixture.profile();
    let mut child = Command::new(env!("CARGO_BIN_EXE_queue-desktop"))
        .arg("--automation-runner")
        .env("PEREGRINE_DATA_DIR", root)
        .env("HOME", root)
        .env("PEREGRINE_NO_KEYCHAIN", "1")
        .current_dir(root)
        .spawn()
        .unwrap();
    let start = Instant::now();
    let journal = loop {
        let data: Value =
            serde_json::from_slice(&fs::read(root.join("automations.json")).unwrap()).unwrap();
        if data["runs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|run| run["status"] != "Running")
        {
            break data;
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!("runner exited early {status:?}")
        }
        if start.elapsed() > Duration::from_secs(15) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("runner timeout: {}", data["runs"]);
        }
        thread::sleep(Duration::from_millis(40));
    };
    fs::write(root.join("automation.resume"), b"resume").unwrap();
    assert!(child.wait().unwrap().success());
    let runs = journal["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0]["status"], "Complete", "{}", runs[0]["detail"]);
    assert_eq!(runs[0]["job"]["handle"], accepted);
    assert_eq!(runs[0]["job"]["counts"][0]["passed"], 1);
    assert_eq!(runs[1]["status"], "Failed");
    assert_eq!(
        runs[1]["job"]["counts"][0]["failed"], 1,
        "{}",
        runs[1]["detail"]
    );
    assert_ne!(runs[1]["job"]["handle"], accepted);
    assert!(
        !root.join(".peregrine-native-jobs").exists(),
        "unexpected stdio fallback"
    );
    assert!(root.join("native-data/services").is_dir());
}
