pub const ENV_CARGO_FEATURES: &str = "KONDUIT_CLIENT_CARGO_FEATURES";

// INFO :: This `build.rs` introduced to "trick" rust analyzer
// to analyze code behind feature flags.
fn main() {
    konduit_build_info::emit();
    println!("cargo::rerun-if-env-changed={ENV_CARGO_FEATURES}");
    if let Ok(features) = std::env::var(ENV_CARGO_FEATURES) {
        for feature in features.split(":").filter(|x| !x.is_empty()) {
            println!("cargo::rustc-cfg=features=\"{}\"", feature.to_lowercase());
        }
    }
}
