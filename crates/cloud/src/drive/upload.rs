//! A session survives an interrupted command. The store's acknowledged
//! offset is authoritative, including when only part of a PUT arrived.

use super::{Drive, FIELDS, Item, checked, decode, invalid};
use crate::native::{self, split};
use crate::upload::{Upload, remember};
use model::place::Failure;
use reqwest::{Response, StatusCode, Url, header};
use ring::digest::{Context, SHA256};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

impl Upload<'_> {
    async fn part(&self, from: u64) -> Result<Vec<u8>, Failure> {
        self.piece(from, crate::stored::PART).await
    }

    async fn digest(&self) -> Result<String, Failure> {
        let mut hash = Context::new(&SHA256);
        let mut at = 0;
        while at < self.size {
            let part = self.part(at).await?;
            hash.update(&part);
            self.progress.add(part.len());
            at += part.len() as u64;
        }
        Ok(model::hex::encode(hash.finish().as_ref()))
    }

    fn noted(&self, parent: &str, old: Option<&native::Item>, digest: &str) -> PathBuf {
        let binding = json!([
            parent,
            self.key,
            old.map(|i| (&i.id, &i.version)),
            digest,
            self.modified.map(|t| (t.seconds, t.nanos))
        ]);
        self.note("drive", &binding)
    }

    pub(super) fn metadata(&self, name: &str, parent: &str, new: bool) -> Value {
        let mut fields = if new {
            json!({"name":name,"parents":[parent]})
        } else {
            json!({})
        };
        fields["mimeType"] = json!("application/octet-stream");
        if let Some(at) = self.modified.and_then(super::kept_time) {
            fields["modifiedTime"] = json!(at);
        }
        fields
    }
}

fn offset(response: &Response, size: u64) -> Result<u64, Failure> {
    let Some(range) = response.headers().get(header::RANGE) else {
        return Ok(0);
    };
    range
        .to_str()
        .ok()
        .and_then(|value| value.strip_prefix("bytes=0-"))
        .and_then(|end| end.parse::<u64>().ok())
        .and_then(|end| end.checked_add(1))
        .filter(|&next| next < size)
        .ok_or_else(invalid)
}

impl Drive {
    // The URL is a capability. It may also have come from disk. Never send
    // a bearer token, or any file bytes, to an origin supplied by a note.
    pub(super) fn session(&self, raw: &str) -> Result<Url, Failure> {
        let url = Url::parse(raw).map_err(|_| invalid())?;
        let upload_path = url.path() == "/upload/drive/v3/files"
            || url
                .path()
                .strip_prefix("/upload/drive/v3/files/")
                .is_some_and(super::valid_id);
        if url.origin().ascii_serialization() != self.base
            || !url.username().is_empty()
            || url.password().is_some()
            || !upload_path
        {
            return Err(invalid());
        }
        Ok(url)
    }

    pub(super) async fn upload(
        &self,
        upload: Upload<'_>,
        old: Option<&native::Item>,
    ) -> Result<(), Failure> {
        let name = split(upload.key).1;
        let parent = self.parent(upload.key).await?;
        let digest = upload.digest().await?;
        let note = upload.noted(&parent, old, &digest);
        let metadata = upload.metadata(name, &parent, old.is_none());
        let endpoint = format!("{}/upload/drive/v3/files", self.base);
        let start = match old {
            None => self.client.post(endpoint),
            Some(item) => self.client.patch(format!("{endpoint}/{}", item.id)),
        };
        let answer = if upload.size == 0 {
            // A zero-length PUT with an unknown range queries a session.
            // A multipart request unambiguously writes an empty file.
            let body = format!(
                "--mux\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{metadata}\r\n--mux\r\nContent-Type: application/octet-stream\r\n\r\n\r\n--mux--\r\n"
            );
            let send = start
                .query(&[("uploadType", "multipart"), ("fields", FIELDS)])
                .header(header::CONTENT_TYPE, "multipart/related; boundary=mux")
                .body(body);
            checked(self.request(send).await?)?
        } else {
            let start = start
                .query(&[("uploadType", "resumable"), ("fields", FIELDS)])
                .header("X-Upload-Content-Type", "application/octet-stream")
                .header("X-Upload-Content-Length", upload.size)
                .json(&metadata);
            let answer = self.resume(&upload, &note, start).await?;
            let _ = std::fs::remove_file(&note);
            answer
        };
        let written: Item = decode(answer).await?;
        if written.size() != Some(upload.size)
            || !super::valid_id(&written.id)
            || written.name != name
            || old.is_some_and(|old| old.id != written.id)
            || !written
                .sha256_checksum
                .is_some_and(|s| s.eq_ignore_ascii_case(&digest))
        {
            return Err(Failure::Corrupt(format!(
                "Drive did not confirm the size and SHA-256 of {}. Check the remote file before retrying.",
                upload.place
            )));
        }
        Ok(())
    }

    async fn resume(
        &self,
        file: &Upload<'_>,
        note: &Path,
        start: reqwest::RequestBuilder,
    ) -> Result<Response, Failure> {
        let mut at = 0;
        let mut session = None;
        if let Ok(raw) = std::fs::read_to_string(note) {
            let url = self.session(&raw)?;
            let query = self
                .client
                .put(url.clone())
                .header(header::CONTENT_LENGTH, 0)
                .header(header::CONTENT_RANGE, format!("bytes */{}", file.size));
            let response = self.request(query).await?;
            match response.status() {
                StatusCode::PERMANENT_REDIRECT => {
                    at = offset(&response, file.size)?;
                    session = Some(url);
                }
                StatusCode::NOT_FOUND | StatusCode::GONE => {}
                _ => return checked(response),
            }
        }
        let url = if let Some(url) = session {
            url
        } else {
            let response = checked(self.request(start).await?)?;
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(invalid)?;
            let url = self.session(location)?;
            remember(note, url.as_str())?;
            url
        };
        loop {
            let bytes = file.part(at).await?;
            let end = at + bytes.len() as u64;
            let put = self
                .client
                .put(url.clone())
                .body(bytes)
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .header(
                    header::CONTENT_RANGE,
                    format!("bytes {at}-{}/{}", end - 1, file.size),
                );
            let response = self.request(put).await?;
            if response.status() != StatusCode::PERMANENT_REDIRECT {
                return checked(response);
            }
            let next = offset(&response, file.size)?;
            if next <= at || next > end {
                return Err(Failure::Unreachable("Drive did not acknowledge the uploaded bytes. Run the command again to resume.".into()));
            }
            file.progress
                .add(usize::try_from(next - at).map_err(|_| invalid())?);
            at = next;
        }
    }
}
