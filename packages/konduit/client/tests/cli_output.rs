//! The CLI's stdout contract: one JSON document by default, nothing on stdout on failure, and
//! no stray `println!` outside `output.rs`. Offline commands only.
#![cfg(feature = "cli")]

use std::process::Command;

const KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";

fn run(args: &[&str]) -> std::process::Output {
    let dir = std::env::temp_dir().join(format!("konduit-cli-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // The default config file, in the working dir; the store paths by env, over it.
    std::fs::write(
        dir.join("konduit-client.toml"),
        format!("signing_key = \"{KEY}\"\ntag = \"74657374\"\n"),
    )
    .unwrap();
    Command::new(env!("CARGO_BIN_EXE_konduit-client-cli"))
        .current_dir(&dir)
        .env_clear()
        .env("KONDUIT_CLIENT_STORE__CONFIG", dir.join("config"))
        .env("KONDUIT_CLIENT_STORE__CACHE", dir.join("cache"))
        .env("KONDUIT_CLIENT_STORE__CHEQUE_BOOK", dir.join("book"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn offline_commands_print_one_json_document() {
    for args in [
        &["info"][..],
        &["config", "list"],
        &["cache", "show"],
        &["cache", "log", "l2"],
        &["cache", "gc"],
    ] {
        let out = run(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice::<serde_json::Value>(&out.stdout)
            .unwrap_or_else(|e| panic!("{args:?}: stdout is not one JSON value: {e}"));
    }
}

#[test]
fn info_has_a_keytag() {
    let out = run(&["info"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["keytag"].as_str().is_some_and(|k| k.len() > 64));
}

#[test]
fn text_format_is_not_json() {
    let out = run(&["--fmt", "text", "info"]);
    assert!(out.status.success());
    assert!(serde_json::from_slice::<serde_json::Value>(&out.stdout).is_err());
}

#[test]
fn failure_leaves_stdout_empty_and_exits_non_zero() {
    // No server is known, so a payment cannot even be quoted.
    let out = run(&["l2", "squash"]);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty(), "stdout: {:?}", out.stdout);
    assert!(!out.stderr.is_empty());
}

#[test]
fn nothing_prints_to_stdout_but_render() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src/bin/konduit-client-cli");
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("output.rs") {
            let src = std::fs::read_to_string(&path).unwrap();
            for (i, line) in src.lines().enumerate() {
                let l = line.trim_start();
                assert!(
                    !l.starts_with("println!")
                        && !l.starts_with("print!")
                        && !l.contains("stdout()"),
                    "{}:{}: write to stdout only through output::render",
                    path.display(),
                    i + 1
                );
            }
        }
    }
}
