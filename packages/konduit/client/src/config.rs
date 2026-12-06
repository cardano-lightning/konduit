//! What a consumer is configured with, and can't rebuild: the adaptors it knows.
//!
//! An adaptor is its url. Everything else about one (its key, its terms) is
//! asked of it, and lives in the [`crate::cache`]. Channels aren't here either:
//! the chain holds them, and a scan finds them.
//!
//! Losing this is annoying, not costly: it is a few urls to add again. So it is
//! plain data, mutated directly, and a platform saves a snapshot of it
//! (`minicbor::to_vec(&config)`) whenever suits. Only the cheque book needs more
//! than that, since losing it can cost money.

#[derive(Debug, Clone, Default, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Config {
    #[n(0)]
    adaptors: Vec<String>,
}

impl Config {
    /// Urls are compared without a trailing slash, so `http://a/` and `http://a` are one adaptor.
    pub fn normalize(url: &str) -> String {
        url.trim().trim_end_matches('/').to_string()
    }

    /// Every adaptor url, in the order added.
    pub fn urls(&self) -> &[String] {
        &self.adaptors
    }

    pub fn get(&self, url: &str) -> Option<&str> {
        let url = Self::normalize(url);
        self.adaptors
            .iter()
            .find(|u| **u == url)
            .map(String::as_str)
    }

    pub fn contains(&self, url: &str) -> bool {
        self.get(url).is_some()
    }

    /// Knows the adaptor. Returns whether it was new.
    pub fn add(&mut self, url: &str) -> bool {
        if self.contains(url) {
            return false;
        }
        self.adaptors.push(Self::normalize(url));
        true
    }

    /// Forgets the adaptor. Returns whether it was known.
    pub fn del(&mut self, url: &str) -> bool {
        let url = Self::normalize(url);
        let was = self.adaptors.len();
        self.adaptors.retain(|u| *u != url);
        self.adaptors.len() != was
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_added_once_and_deleted() {
        let mut config = Config::default();
        assert!(config.add("http://a"));
        assert!(!config.add("http://a/"));
        assert!(config.add("http://b"));
        assert_eq!(config.urls(), ["http://a", "http://b"]);
        assert!(config.contains("http://b/"));

        assert!(config.del("http://a/"));
        assert!(!config.del("http://nope"));
        assert_eq!(config.urls(), ["http://b"]);
    }

    #[test]
    fn a_config_round_trips_through_cbor() {
        let mut config = Config::default();
        config.add("http://a");
        config.add("http://b");
        let back: Config = minicbor::decode(&minicbor::to_vec(&config).unwrap()).unwrap();
        assert_eq!(back, config);
    }
}
