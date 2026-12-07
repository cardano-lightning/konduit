//! Generates the mutually-consistent config files for the local demo:
//! merchant <- gateway <- consumer. The two server roles are
//! `konduit-server` processes: `<role>.toml` is a layer of their config
//! (`[cln]`), its signer key in `secrets/<role>.key`, which is also their
//! `signing_key_file`. The nix dev-env runs this as
//! `generate-cln-demo-configs`:
//!
//!   cargo run -p cln-rail --example consumer_gateway_merchant
//!
//! The consumer has no config of its own: it is `konduit-client`, which
//! takes its key, tag and server from the environment, and names the
//! rail on the command line:
//!
//!   KONDUIT_SIGNING_KEY=<consumer key> \
//!     KONDUIT_TAG=<consumer-gateway tag, hex> \
//!     KONDUIT_SERVER_URL=http://127.0.0.1:5663 \
//!     konduit-client -y l2 cln --payee http://127.0.0.1:5664 --amount 1000

use cln_rail::{channel, commits, config::Config};
use konduit_core::{SigningKey, Tag};

// Fixed, obviously-fake signing keys — distinct per party so the demo
// is internally consistent, never meant for real use.
const CONSUMER_KEY: [u8; 32] = [1; 32];
const GATEWAY_KEY: [u8; 32] = [2; 32];
const MERCHANT_KEY: [u8; 32] = [3; 32];

const CONSUMER_GATEWAY_TAG: &[u8] = b"consumer-gateway";
const GATEWAY_MERCHANT_TAG: &[u8] = b"gateway-merchant";

fn main() -> anyhow::Result<()> {
    let gateway_url =
        std::env::var("CLN_GATEWAY_URL").unwrap_or_else(|_| "127.0.0.1:7652".to_string());
    let merchant_url =
        std::env::var("CLN_MERCHANT_URL").unwrap_or_else(|_| "127.0.0.1:7653".to_string());
    // No fee here: konduit's own fee is konduit's (KONDUIT_FEE, read by
    // konduit-server), and the rail charges nothing of its own.
    let gateway_signer = SigningKey::from(GATEWAY_KEY);
    let merchant_signer = SigningKey::from(MERCHANT_KEY);

    let gateway_vkey = gateway_signer.verifying_key();
    let merchant_vkey = merchant_signer.verifying_key();

    let cg_tag = Tag::from(CONSUMER_GATEWAY_TAG.to_vec());
    let gm_tag = Tag::from(GATEWAY_MERCHANT_TAG.to_vec());

    // Where each peer is reached. A known key is a peer that could be
    // paid; the channel entries below are the ones actually held.
    let gateway_known = channel::KnownKey {
        key: gateway_vkey,
        base_url: format!("http://{gateway_url}"),
        media_type: Default::default(),
    };
    let merchant_known = channel::KnownKey {
        key: merchant_vkey,
        base_url: format!("http://{merchant_url}"),
        media_type: Default::default(),
    };

    // --- merchant config: no outbound peers, since it is the terminal
    //     payee and pays no one onward ---
    let merchant = Config {
        signer: cln_rail::signer::Config { key: MERCHANT_KEY },
        outbound: cln_rail::channels::Config {
            known_keys: vec![],
            channels: vec![],
        },
        known_commits: commits_config("merchant"),
    };

    // --- gateway config: one outbound peer, the merchant ---
    let gateway = Config {
        signer: cln_rail::signer::Config { key: GATEWAY_KEY },
        outbound: cln_rail::channels::Config {
            known_keys: vec![merchant_known],
            channels: vec![channel::Entry {
                key: merchant_vkey,
                tag: gm_tag.clone(),
            }],
        },
        known_commits: commits_config("gateway"),
    };

    write_example_configs(&merchant, &gateway)?;
    // The consumer has no TOML; what it needs is an environment, and it
    // is generated here for the same reason the TOMLs are: so the key,
    // the tag and the url it pays through cannot drift from the
    // channels configured above.
    write_consumer_env(&gateway_known.base_url, &cg_tag)?;
    write_wallet_envs()?;
    Ok(())
}

/// The consumer's environment, regenerated every run — unlike
/// `.env.<role>`, which is kept once written.
fn write_consumer_env(server_url: &str, tag: &Tag) -> anyhow::Result<()> {
    let dir = config_dir();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("consumer.env");
    std::fs::write(
        &path,
        format!(
            "KONDUIT_SIGNING_KEY={}\nKONDUIT_TAG={}\nKONDUIT_SERVER_URL={}\n",
            hex::encode(CONSUMER_KEY),
            hex::encode(tag.as_ref()),
            server_url,
        ),
    )?;
    println!("wrote {}", path.display());
    Ok(())
}

/// Where a role's rail keeps what it has committed: `CLN_EXAMPLE_STATE_DIR`
/// if set, else beside its config, so a demo rerun that keeps the config dir
/// keeps the commitments its servers are still answering for.
fn commits_config(role: &str) -> commits::Config {
    let dir = std::env::var_os("CLN_EXAMPLE_STATE_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(config_dir);
    commits::Config {
        path: Some(dir.join(format!("commits.{role}.json"))),
    }
}

fn config_dir() -> std::path::PathBuf {
    std::env::var_os("CLN_EXAMPLE_CONFIG_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("pay_example"))
}

/// Each server role's rail config as a `konduit-server` config layer: under `[cln]`, its
/// signer key a file reference to `secrets/<role>.key` (written by [`write_wallet_envs`]).
fn write_example_configs(merchant: &Config, gateway: &Config) -> anyhow::Result<()> {
    #[derive(serde::Serialize)]
    struct Layer<'a> {
        cln: &'a Config,
    }
    let dir = config_dir();
    std::fs::create_dir_all(&dir)?;

    for (name, cln) in [("merchant", merchant), ("gateway", gateway)] {
        let key = format!("secrets/{name}.key");
        let text = konduit_config::template(&Layer { cln }, &[("cln.signer.key", &key)])?;
        let path = dir.join(format!("{name}.toml"));
        std::fs::write(&path, text)?;
        println!("wrote {}", path.display());
    }

    Ok(())
}

/// Writes one `.env.<name>` file per party (konduit-cli's own dotenv
/// convention — see `DefaultPath`), carrying the same signing key as its CLN
/// TOML config above. `konduit-cli` reads `KONDUIT_WALLET`, and the
/// konduit-server processes read `KONDUIT_SIGNING_KEY` — both set to the
/// identical hex key here so that whoever opens an on-chain Konduit channel
/// to a party (consumer -> gateway, gateway -> merchant) signs with exactly
/// the key that party's CLN context uses to recognize and sign commits for
/// that channel's keytag.
///
/// Also `secrets/<name>.key`, the same key as a key file, which konduit configs refer to.
///
/// Never overwrites a file that's already there: these are meant to be
/// stable across reruns, unlike the TOML configs above which are
/// regenerated every time.
fn write_wallet_envs() -> anyhow::Result<()> {
    let dir = config_dir();
    std::fs::create_dir_all(&dir)?;

    for (name, key) in [
        ("consumer", CONSUMER_KEY),
        ("gateway", GATEWAY_KEY),
        ("merchant", MERCHANT_KEY),
    ] {
        let path = dir.join(format!(".env.{name}"));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        match opts.open(&path) {
            Ok(mut file) => {
                let hex_key = hex::encode(key);
                use std::io::Write;
                writeln!(file, "KONDUIT_WALLET={hex_key}")?;
                writeln!(file, "KONDUIT_SIGNING_KEY={hex_key}")?;
                println!("wrote {}", path.display());
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                println!("kept existing {}", path.display());
            }
            Err(err) => return Err(err.into()),
        }
        // The same key as a key file, for `<name>_file` refs in konduit configs.
        let path = dir.join(format!("secrets/{name}.key"));
        match path.exists() {
            false => {
                konduit_config::key::write(&path, &key)?;
                println!("wrote {}", path.display());
            }
            true if konduit_config::key::read(&path)? == key => {}
            true => anyhow::bail!("{}: not the demo key for {name}", path.display()),
        }
    }

    Ok(())
}
