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
        format!("wallet_key = \"{KEY}\"\n[keys]\nme = \"{KEY}\"\n"),
    )
    .unwrap();
    Command::new(env!("CARGO_BIN_EXE_konduit-client-cli"))
        .current_dir(&dir)
        .env_clear()
        .env("KONDUIT_CLIENT_STATE__CACHE", dir.join("cache"))
        .env("KONDUIT_CLIENT_STATE__CHEQUE_BOOK", dir.join("book"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn offline_commands_print_one_json_document() {
    for args in [
        &["info"][..],
        &["adaptor", "info"],
        &["adaptor", "list"],
        &["state", "prune"],
        &["status"],
    ] {
        let out = run(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice::<serde_json::Value>(&out.stdout)
            .unwrap_or_else(|e| panic!("{args:?}: stdout is not one JSON value: {e}"));
    }
}

#[test]
fn info_names_the_keys_and_the_wallet() {
    let out = run(&["info"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["keys"]["me"].as_str().is_some_and(|k| k.len() == 64));
    assert_eq!(v["keys"]["me"], v["wallet_key"]);
}

/// Without a chain or adaptors, `status` still answers: from the cache, saying so. (The full
/// shape is pinned in `status.rs`.)
#[test]
fn status_without_a_chain_reports_the_cache() {
    let out = run(&["status"]);
    assert!(out.status.success(), "{out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["l1_source"], "cache");
    assert!(
        v["l1_error"]
            .as_str()
            .is_some_and(|e| e.contains("cardano"))
    );
    assert_eq!(v["channels"], serde_json::json!([]));
    assert_eq!(v["adaptors"], serde_json::json!({}));
    assert!(v["wallet"].get("lovelace").is_none(), "{v}");

    let out = run(&["--fmt", "text", "status"]);
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("no channels for our keys"), "{text}");
}

#[test]
fn a_channel_by_tag_names_the_tag_when_none_matches() {
    let out = run(&["l2", "squash", "--channel", "tag:@nope"]);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("no channel has tag @nope"), "{err}");

    let out = run(&["l2", "squash", "--channel", "tag:zz"]);
    assert!(!out.status.success());
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("not a tag"), "{err}");
    // A malformed selector is a usage error, as clap reports one.
    assert_eq!(out.status.code(), Some(2));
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
    // One line, saying what went wrong.
    let err = String::from_utf8(out.stderr).unwrap();
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(err.starts_with("error: no channel is open"), "{err}");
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

/// A fresh working dir holding `toml` as the default config, for tests that look at the file.
fn fresh(name: &str, toml: Option<&str>) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("konduit-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    if let Some(toml) = toml {
        std::fs::write(dir.join("konduit-client.toml"), toml).unwrap();
    }
    dir
}

fn run_in(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_konduit-client-cli"))
        .current_dir(dir)
        .env_clear()
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn adaptor_info_does_not_touch_the_config() {
    // Nothing listens on port 9: the adaptor is unreachable, and the error says which.
    let toml = format!(
        "# mine\nwallet_key = \"{KEY}\"\n[adaptors.gone] # unreachable\nurl = \"http://127.0.0.1:9/\"\n"
    );
    let dir = fresh("info", Some(&toml));
    let out = run_in(&dir, &["adaptor", "info"]);
    // The only adaptor down: no adaptor answered, an error naming it.
    assert!(!out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("gone"),
        "{out:?}"
    );
    let file = dir.join("konduit-client.toml");
    assert_eq!(std::fs::read_to_string(file).unwrap(), toml);
    let left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !left.iter().any(|n| n.contains("config")),
        "no config store is written: {left:?}"
    );
}

#[test]
fn adaptor_add_and_del_keep_comments() {
    let toml = format!("# my wallet\nwallet_key = \"{KEY}\" # inline\n");
    let dir = fresh("adaptor", Some(&toml));
    let out = run_in(
        &dir,
        &["adaptor", "add", "gateway", "http://127.0.0.1:5663/"],
    );
    assert!(out.status.success(), "{out:?}");
    let file = dir.join("konduit-client.toml");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.starts_with(&toml), "{text}");

    let out = run_in(&dir, &["adaptor", "list"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v, serde_json::json!({ "gateway": "http://127.0.0.1:5663" }));

    let again = run_in(&dir, &["adaptor", "add", "gateway", "http://x"]);
    assert!(!again.status.success());
    assert!(
        run_in(&dir, &["adaptor", "del", "gateway"])
            .status
            .success()
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), toml);
    assert!(
        !run_in(&dir, &["adaptor", "del", "gateway"])
            .status
            .success()
    );
}

#[test]
fn init_writes_once() {
    let dir = fresh("init", None);
    let out = run_in(&dir, &["init"]);
    assert!(out.status.success(), "{out:?}");
    let file = dir.join("konduit-client.toml");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("wallet_key_file"), "{text}");
    let out = run_in(&dir, &["init"]);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    // The skeleton takes an adaptor.
    assert!(
        run_in(&dir, &["adaptor", "add", "g", "http://g"])
            .status
            .success()
    );
}

/// State files in JSON and TOML, by extension: loaded, and dumped in any format.
#[cfg(feature = "human")]
#[test]
fn state_files_by_extension() {
    let toml = format!(
        "wallet_key = \"{KEY}\"\n[keys]\nme = \"{KEY}\"\n[state]\ncheque_book = \"s/book.toml\"\ncache = \"s/cache.json\"\nhistory = \"s/history.toml\"\n"
    );
    let dir = fresh("state", Some(&toml));
    let out = run_in(&dir, &["state", "prune"]);
    assert!(out.status.success(), "{out:?}");
    // The cheque book was opened: its journal sits beside it, whatever the book's format.
    assert!(dir.join("s/book.toml.journal").exists());

    let out = run_in(&dir, &["state", "dump", "history", "--to", "toml"]);
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("next_seq = 0"), "{text}");
    let out = run_in(&dir, &["state", "dump", "cheque-book", "--to", "json"]);
    assert!(out.status.success(), "{out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["stubs"].is_object(), "{v}");
    // CBOR goes out as bytes (stdout is a pipe here, not a terminal): a struct is an array.
    let out = run_in(&dir, &["state", "dump", "cache", "--to", "cbor"]);
    assert!(out.status.success(), "{out:?}");
    assert!(matches!(out.stdout.first(), Some(0x80..=0x9f)), "{out:?}");
}

/// Without `human`, a JSON or TOML state path is refused, not misread as CBOR.
#[cfg(not(feature = "human"))]
#[test]
fn json_state_is_refused_without_human() {
    let toml = format!("wallet_key = \"{KEY}\"\n[state]\nhistory = \"s/history.json\"\n");
    let dir = fresh("no-human", Some(&toml));
    for args in [
        &["state", "prune"][..],
        &["state", "dump", "history", "--to", "cbor"],
    ] {
        let out = run_in(&dir, args);
        assert!(!out.status.success(), "{args:?}: {out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("`human` feature"), "{args:?}: {err}");
        assert!(err.contains("s/history.json"), "{args:?}: {err}");
    }
    // Nor dumped to JSON.
    let dir = fresh("no-human-dump", Some(&format!("wallet_key = \"{KEY}\"\n")));
    let out = run_in(&dir, &["state", "dump", "history", "--to", "json"]);
    assert!(!out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("`human` feature"));
}
