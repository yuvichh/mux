//! mux: swarm distribution of large artifacts over QUIC.
//!
//! This crate is the one other programs depend on. It gathers the pieces
//! that live in their own crates: the data model, the engine, local storage
//! and machine-to-machine transfer.

// Every public item is documented.
#![warn(missing_docs)]
// A library must not panic on bad input. Tests may.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod origins;
pub mod sync;

#[cfg(feature = "cloud")]
pub use ::cloud;
pub use ::crypt;
pub use ::engine;
pub use ::fs as store;
#[cfg(feature = "ssh")]
pub use ::ssh;
#[cfg(feature = "web")]
pub use ::web;
pub use model::location::{Cloud, Crypt, Location, Protocol, Remote};
pub use model::{artifact, filter, keeper, listing, mirror, place};
pub use peer::{Error, Result, net, swarm};

/// Every kind of place this build can use: the protocols of the backends
/// compiled into it.
pub fn protocols() -> Vec<Protocol> {
    let mut all = Vec::from(store::PROTOCOLS);
    #[cfg(feature = "web")]
    all.extend(web::PROTOCOLS);
    all.extend(peer::PROTOCOLS);
    #[cfg(feature = "ssh")]
    all.extend(ssh::PROTOCOLS);
    #[cfg(feature = "cloud")]
    all.extend(cloud::PROTOCOLS);
    all.extend(crypt::PROTOCOLS);
    all
}

/// Reads a location as a person types it: a path, a web address or a
/// ticket.
///
/// # Errors
///
/// Returns [`Error::InvalidLocation`] with a sentence that says what to type
/// instead, or [`Error::InvalidTicket`] for a ticket that cannot be read.
pub fn locate(text: &str) -> Result<Location> {
    Ok(Location::parse(text, &protocols())?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locate_reads_the_places_this_build_lists() {
        assert_eq!(locate("./data").unwrap(), Location::Local("./data".into()));
        assert_eq!(locate("peer:").unwrap(), Location::Serve);

        let error = locate("magnet:?xt=urn:btih:abc").unwrap_err();
        assert!(matches!(error, Error::InvalidLocation(_)), "{error}");
        let listed: Vec<&str> = protocols().iter().map(|p| p.scheme).collect();
        assert!(error.to_string().contains(&listed.join(", ")), "{error}");
    }

    #[test]
    fn hub_snapshots_are_read_only_web_sources() {
        let place = locate("hf://org/model@v1/weights.bin");
        if cfg!(feature = "web") {
            assert_eq!(place.unwrap().to_string(), "hf://org/model@v1/weights.bin");
            assert!(
                protocols()
                    .iter()
                    .any(|p| p.scheme == "hf" && p.reads && !p.writes)
            );
        } else {
            assert!(
                place
                    .unwrap_err()
                    .to_string()
                    .contains("without the `web` feature")
            );
        }
    }

    /// A place in a store is one in a build that has the `cloud` feature,
    /// and in one that has not, the refusal names the feature.
    #[test]
    fn a_place_in_a_store_is_read_by_a_build_that_can_reach_it() {
        let read = locate("s3://bucket/some/key");
        if cfg!(feature = "cloud") {
            let place = Cloud {
                scheme: "s3".into(),
                bucket: "bucket".into(),
                path: "some/key".into(),
                folder: false,
            };
            assert_eq!(read.unwrap(), Location::Cloud(place));
        } else {
            let refused = read.unwrap_err().to_string();
            assert!(refused.contains("without the `cloud` feature"), "{refused}");
        }
    }

    /// A web address is a place in a build that has the `web` feature, and
    /// in one that has not, the refusal names the feature.
    #[test]
    fn a_web_address_is_read_by_a_build_that_can_fetch_it() {
        let read = locate("https://example.org/big.iso");
        if cfg!(feature = "web") {
            let address = Location::Web("https://example.org/big.iso".into());
            assert_eq!(read.unwrap(), address);
        } else {
            let refused = read.unwrap_err().to_string();
            assert!(refused.contains("without the `web` feature"), "{refused}");
        }
    }
}
