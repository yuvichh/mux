//! What a registry says an image is made of, and what it is copied as.

use model::artifact::{FileDigest, Hash};
use model::hex;
use model::listing::pinned::Pinned;
use model::location::Image;
use model::place::{Failure, Foreknown};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// The kinds of manifest that are asked for: OCI's and Docker's, of one
/// image and of several.
pub(super) const KINDS: &str = "application/vnd.oci.image.index.v1+json, \
     application/vnd.oci.image.manifest.v1+json, \
     application/vnd.docker.distribution.manifest.list.v2+json, \
     application/vnd.docker.distribution.manifest.v2+json";

/// What names a layer that is a file, as ORAS writes it.
const TITLE: &str = "org.opencontainers.image.title";
/// Set on a layer that is a folder packed into one file.
const UNPACK: &str = "io.deis.oras.content.unpack";
const CHART: &str = "application/vnd.cncf.helm.config.v1+json";

/// A digest that everything here is named by.
pub(super) type Sha = [u8; 32];

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Descriptor {
    pub media_type: String,
    digest: String,
    pub size: u64,
    #[serde(default)]
    annotations: HashMap<String, String>,
    platform: Option<Platform>,
}

#[derive(Debug, Clone, Deserialize)]
struct Platform {
    os: String,
    architecture: String,
    variant: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Written {
    media_type: Option<String>,
    manifests: Option<Vec<Descriptor>>,
    config: Option<Descriptor>,
    layers: Option<Vec<Descriptor>>,
}

/// What one manifest says.
#[derive(Debug)]
pub(super) enum Said {
    /// Several manifests, as one for each platform.
    Several(Vec<Descriptor>),
    /// One image or artifact.
    One {
        config: Descriptor,
        layers: Vec<Descriptor>,
    },
}

/// One manifest, as the registry sent it.
#[derive(Debug)]
pub(super) struct Manifest {
    pub bytes: Vec<u8>,
    pub sha: Sha,
    pub media_type: String,
    pub said: Said,
}

/// Where the bytes of a file of the copy are.
#[derive(Debug, Clone)]
pub(super) enum Content {
    Here(Vec<u8>),
    Blob(Sha),
}

/// The files an image is copied as.
#[derive(Debug, Default)]
pub(super) struct Files {
    pub listed: Vec<Pinned>,
    pub content: HashMap<String, Content>,
}

pub(super) fn odd(place: &Image) -> Failure {
    Failure::Corrupt(format!(
        "{} answered for {place} with a manifest mux cannot read. Check the name and the tag.",
        place.registry()
    ))
}

impl Descriptor {
    pub(super) fn sha(&self, place: &Image) -> Result<Sha, Failure> {
        let hex = self.digest.strip_prefix("sha256:");
        hex.and_then(hex::decode_32).ok_or_else(|| {
            Failure::Fatal(format!(
                "{place} names what it holds by {:?}, and mux checks SHA-256 digests only.",
                self.digest.split(':').next().unwrap_or_default()
            ))
        })
    }

    fn is_for(&self, wanted: &str) -> bool {
        let mut wanted = wanted.split('/');
        self.platform.as_ref().is_some_and(|has| {
            wanted.next() == Some(&has.os)
                && wanted.next() == Some(&has.architecture)
                // A variant matters only to whoever names one.
                && wanted.next().is_none_or(|v| Some(v) == has.variant.as_deref())
        })
    }
}

impl std::fmt::Display for Platform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.os, self.architecture)?;
        self.variant.iter().try_for_each(|v| write!(f, "/{v}"))
    }
}

impl Manifest {
    pub(super) fn read(
        bytes: Vec<u8>,
        sha: Sha,
        sent_as: Option<&str>,
        place: &Image,
    ) -> Result<Self, Failure> {
        let written: Written = serde_json::from_slice(&bytes).map_err(|_| odd(place))?;
        let sent_as = sent_as.map(|kind| kind.split(';').next().unwrap_or(kind).trim());
        let media_type = written.media_type.as_deref().or(sent_as);
        let media_type = media_type.unwrap_or_default().to_owned();
        // One that could be read as either kind is read as neither.
        let said = match (written.manifests, written.config, written.layers) {
            (Some(several), None, None) => Said::Several(several),
            (None, Some(config), Some(layers)) => Said::One { config, layers },
            _ => return Err(odd(place)),
        };
        if !KINDS.split(", ").any(|kind| kind.trim() == media_type) {
            return Err(odd(place));
        }
        Ok(Self {
            bytes,
            sha,
            media_type,
            said,
        })
    }

    /// The one manifest of several that is for the platform `wanted`.
    pub(super) fn for_platform(&self, wanted: &str, place: &Image) -> Result<&Descriptor, Failure> {
        let Said::Several(several) = &self.said else {
            return Err(Failure::Fatal(format!(
                "{place} is one image and not one for each platform. Leave out ?platform=."
            )));
        };
        several
            .iter()
            .find(|one| one.is_for(wanted))
            .ok_or_else(|| {
                let there: BTreeSet<String> = several
                    .iter()
                    .filter_map(|one| one.platform.as_ref())
                    .filter(|platform| platform.os != "unknown")
                    .map(ToString::to_string)
                    .collect();
                let there: Vec<String> = there.into_iter().collect();
                Failure::Absent(format!(
                    "{place} is not there for that platform. It is there for {}.",
                    there.join(", ")
                ))
            })
    }
}

impl Files {
    fn add(&mut self, path: String, size: u64, digest: FileDigest, content: Content) {
        self.listed.push(Pinned {
            path: path.clone(),
            size,
            known: Foreknown {
                validator: digest.bytes().to_vec(),
                digest: Some(digest),
                hint: None,
            },
        });
        self.content.insert(path, content);
    }

    fn here(&mut self, path: &str, bytes: Vec<u8>) {
        let digest = FileDigest::Blake3(Hash::of(&bytes));
        self.add(
            path.into(),
            bytes.len() as u64,
            digest,
            Content::Here(bytes),
        );
    }

    /// The layers of an artifact as the files they are, if every one of
    /// them is a file with a name: what `oras pull` and `helm pull` leave.
    pub(super) fn of_an_artifact(root: &Manifest, place: &Image) -> Result<Option<Self>, Failure> {
        let Said::One { config, layers } = &root.said else {
            return Ok(None);
        };
        let chart = config.media_type == CHART;
        let title_of = |layer: &Descriptor| {
            if layer.annotations.get(UNPACK).is_some_and(|v| v == "true") {
                return None;
            }
            let title = layer.annotations.get(TITLE).cloned();
            title.or_else(|| {
                let tag = place.tag().filter(|_| chart)?;
                let of = place.repo().rsplit('/').next()?;
                match layer.media_type.as_str() {
                    kind if kind.contains("helm.chart.content") => Some(format!("{of}-{tag}.tgz")),
                    kind if kind.contains("helm.chart.provenance") => {
                        Some(format!("{of}-{tag}.tgz.prov"))
                    }
                    _ => None,
                }
            })
        };
        let names: Option<Vec<String>> = layers.iter().map(title_of).collect();
        let Some(names) = names.filter(|names| !names.is_empty()) else {
            return Ok(None);
        };
        let mut files = Self::default();
        for (layer, name) in layers.iter().zip(names) {
            let sha = layer.sha(place)?;
            files.add(
                name,
                layer.size,
                FileDigest::Sha256(sha),
                Content::Blob(sha),
            );
        }
        Ok(Some(files))
    }

    /// An image layout: every manifest from `root` down, and everything
    /// they name, each once and under its digest.
    pub(super) fn of_a_layout(
        root: &Manifest,
        all: &BTreeMap<Sha, Manifest>,
        place: &Image,
    ) -> Result<Self, Failure> {
        let mut files = Self::default();
        let mut there = BTreeSet::new();
        let path = |sha: &Sha| format!("blobs/sha256/{}", hex::encode(sha));
        for manifest in all.values() {
            there.insert(manifest.sha);
            let (size, digest) = (manifest.bytes.len(), FileDigest::Sha256(manifest.sha));
            let content = Content::Here(manifest.bytes.clone());
            files.add(path(&manifest.sha), size as u64, digest, content);
        }
        for manifest in all.values() {
            let Said::One { config, layers } = &manifest.said else {
                continue;
            };
            for blob in std::iter::once(config).chain(layers) {
                let sha = blob.sha(place)?;
                if there.insert(sha) {
                    let digest = FileDigest::Sha256(sha);
                    files.add(path(&sha), blob.size, digest, Content::Blob(sha));
                }
            }
        }
        files.here("oci-layout", br#"{"imageLayoutVersion":"1.0.0"}"#.to_vec());
        files.here("index.json", index(root, place).into_bytes());
        Ok(files)
    }
}

/// The file that says where a layout begins. The names in it are what
/// `docker load` and `podman` call the image.
fn index(root: &Manifest, place: &Image) -> String {
    let mut names = serde_json::Map::new();
    if let Some(tag) = place.tag() {
        let whole = format!("{}/{}:{tag}", place.registry(), place.repo());
        names.insert("io.containerd.image.name".into(), whole.into());
        names.insert("org.opencontainers.image.ref.name".into(), tag.into());
    }
    let index = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.index.v1+json",
        "manifests": [{
            "mediaType": root.media_type,
            "digest": format!("sha256:{}", hex::encode(&root.sha)),
            "size": root.bytes.len(),
            "annotations": names,
        }],
    });
    index.to_string()
}
