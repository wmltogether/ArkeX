// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! App-managed SMB sessions and share trees. Native mounts are outside this adapter.

use std::collections::{HashMap, hash_map::Entry as MapEntry};
use std::io::{self, Read, Write};
use std::time::Duration;

use arke_core::remote::RemoteUrl;
use arke_core::{Entry, EntryKind};
use smb2::{ClientConfig, DirectoryEntry, FileInfo, SmbClient, Tree};
use tokio::sync::Mutex;

use crate::{RemoteError, RemoteResult, TransferSink};

const CHUNK: usize = 256 * 1024;

struct Session {
    client: SmbClient,
    trees: HashMap<String, Tree>,
}

impl Session {
    async fn share(&mut self, name: &str) -> smb2::Result<(&mut SmbClient, &mut Tree)> {
        let tree = match self.trees.entry(name.to_owned()) {
            MapEntry::Occupied(entry) => entry.into_mut(),
            MapEntry::Vacant(entry) => entry.insert(self.client.connect_share(name).await?),
        };
        Ok((&mut self.client, tree))
    }
}

pub(crate) struct SmbConn {
    session: Mutex<Session>,
}

pub(crate) fn item_path(url: &RemoteUrl) -> RemoteResult<(&str, &str)> {
    let (share, path) = url
        .path
        .trim_start_matches('/')
        .split_once('/')
        .ok_or(RemoteError::Denied)?;
    if share.is_empty() || path.is_empty() {
        return Err(RemoteError::Denied);
    }
    Ok((share, path))
}

fn account(user: &str) -> (&str, &str) {
    user.split_once('\\').unwrap_or(("", user))
}

impl SmbConn {
    pub(crate) async fn connect(url: &RemoteUrl, secret: Option<String>) -> RemoteResult<Self> {
        let user = url.user.as_deref().ok_or(RemoteError::NeedsLogin)?;
        let (domain, username) = account(user);
        if username.is_empty() {
            return Err(RemoteError::NeedsLogin);
        }
        let addr = if url.host.contains(':') {
            format!("[{}]:{}", url.host, url.port)
        } else {
            format!("{}:{}", url.host, url.port)
        };
        let config = ClientConfig {
            addr,
            username: username.to_owned(),
            password: secret.unwrap_or_default(),
            domain: domain.to_owned(),
            timeout: Duration::from_secs(10),
            response_timeout: Some(Duration::from_secs(30)),
            auto_reconnect: false,
            dfs_target_policy: smb2::DfsTargetPolicy::SameServerOnly,
            ..Default::default()
        };
        let client = SmbClient::connect(config)
            .await
            .map_err(|error| describe(error, url))?;
        Ok(Self {
            session: Mutex::new(Session {
                client,
                trees: HashMap::new(),
            }),
        })
    }

    pub(crate) async fn is_closed(&self) -> bool {
        self.session
            .lock()
            .await
            .client
            .connection()
            .is_disconnected()
    }

    pub(crate) async fn list(&self, url: &RemoteUrl) -> RemoteResult<Vec<Entry>> {
        let mut session = self.session.lock().await;
        if url.is_root() {
            let shares = session.client.list_shares().await;
            drop(session);
            return shares
                .map(|shares| {
                    shares
                        .into_iter()
                        .map(|share| Entry::new(share.name, EntryKind::Dir, 0, None, 0))
                        .collect()
                })
                .map_err(|error| describe(error, url));
        }
        let (share, path) = url
            .path
            .trim_start_matches('/')
            .split_once('/')
            .unwrap_or_else(|| (url.path.trim_start_matches('/'), ""));
        let (client, tree) = session
            .share(share)
            .await
            .map_err(|error| describe(error, url))?;
        let entries = client.list_directory(tree, path).await;
        drop(session);
        entries
            .map(|entries| {
                entries
                    .into_iter()
                    .filter(|entry| entry.name != "." && entry.name != "..")
                    .map(directory_entry)
                    .collect()
            })
            .map_err(|error| describe(error, url))
    }

    pub(crate) async fn stat(&self, url: &RemoteUrl) -> RemoteResult<Entry> {
        if url.is_root() {
            self.list(url).await?;
            return Ok(Entry::new(url.host.clone(), EntryKind::Dir, 0, None, 0));
        }
        let (share, path) = url
            .path
            .trim_start_matches('/')
            .split_once('/')
            .unwrap_or_else(|| (url.path.trim_start_matches('/'), ""));
        let mut session = self.session.lock().await;
        let (client, tree) = session
            .share(share)
            .await
            .map_err(|error| describe(error, url))?;
        let info = client
            .stat(tree, path)
            .await
            .map_err(|error| describe(error, url))?;
        drop(session);
        Ok(file_entry(url.name().unwrap_or(share), info))
    }

    pub(crate) async fn mkdir(&self, url: &RemoteUrl) -> RemoteResult<()> {
        let (share, path) = item_path(url)?;
        let mut session = self.session.lock().await;
        let (client, tree) = session
            .share(share)
            .await
            .map_err(|error| describe(error, url))?;
        let result = client.create_directory(tree, path).await;
        drop(session);
        result.map_err(|error| describe(error, url))
    }

    pub(crate) async fn rename(&self, from: &RemoteUrl, to: &RemoteUrl) -> RemoteResult<()> {
        if !from.can_rename_to(to) {
            return Err(RemoteError::Denied);
        }
        let (share, source) = item_path(from)?;
        let (_, destination) = item_path(to)?;
        let mut session = self.session.lock().await;
        let (client, tree) = session
            .share(share)
            .await
            .map_err(|error| describe(error, from))?;
        let result = client.rename(tree, source, destination).await;
        drop(session);
        result.map_err(|error| describe(error, from))
    }

    pub(crate) async fn remove(&self, url: &RemoteUrl, kind: EntryKind) -> RemoteResult<()> {
        let (share, path) = item_path(url)?;
        let mut session = self.session.lock().await;
        let (client, tree) = session
            .share(share)
            .await
            .map_err(|error| describe(error, url))?;
        let result = match kind {
            EntryKind::Dir => client.delete_directory(tree, path).await,
            EntryKind::Link { .. } => client.delete_link(tree, path).await,
            EntryKind::File => client.delete_file(tree, path).await,
        };
        drop(session);
        result.map_err(|error| describe(error, url))
    }

    pub(crate) async fn download(
        &self,
        url: &RemoteUrl,
        out: &mut dyn Write,
        limit: u64,
        sink: &dyn TransferSink,
    ) -> RemoteResult<()> {
        if sink.cancelled() {
            return Err(RemoteError::Cancelled);
        }
        let (share, path) = item_path(url)?;
        let reader = {
            let mut session = self.session.lock().await;
            let (client, tree) = session
                .share(share)
                .await
                .map_err(|error| describe(error, url))?;
            let result = client.open_file_reader(tree, path).await;
            drop(session);
            result.map_err(|error| describe(error, url))?
        };
        let limit = limit.min(reader.size());
        let result = async {
            let mut offset = 0;
            while offset < limit {
                if sink.cancelled() {
                    return Err(RemoteError::Cancelled);
                }
                let bytes = reader
                    .read_at(offset, (limit - offset).min(CHUNK as u64))
                    .await
                    .map_err(|error| describe(error, url))?;
                if bytes.is_empty() {
                    return Err(RemoteError::Lost);
                }
                out.write_all(&bytes)?;
                offset += bytes.len() as u64;
                sink.add_bytes(bytes.len() as u64);
            }
            Ok(())
        }
        .await;
        let closed = reader.close().await.map_err(|error| describe(error, url));
        result.and(closed)
    }

    pub(crate) async fn upload(
        &self,
        url: &RemoteUrl,
        source: &mut dyn Read,
        len: u64,
        sink: &dyn TransferSink,
    ) -> RemoteResult<()> {
        if sink.cancelled() {
            return Err(RemoteError::Cancelled);
        }
        let (share, path) = item_path(url)?;
        let mut writer = {
            let mut session = self.session.lock().await;
            let (client, tree) = session
                .share(share)
                .await
                .map_err(|error| describe(error, url))?;
            let result = client.create_file_writer_exclusive(tree, path).await;
            drop(session);
            result.map_err(|error| describe(error, url))?
        };
        let result = async {
            let mut left = len;
            let mut bytes = vec![0; CHUNK];
            while left > 0 {
                if sink.cancelled() {
                    return Err(RemoteError::Cancelled);
                }
                let want = usize::try_from(left).map_or(CHUNK, |left| left.min(CHUNK));
                let n = source.read(&mut bytes[..want])?;
                if n == 0 {
                    return Err(RemoteError::Local(io::ErrorKind::UnexpectedEof.into()));
                }
                writer
                    .write_chunk(&bytes[..n])
                    .await
                    .map_err(|error| describe(error, url))?;
                left -= n as u64;
                sink.add_bytes(n as u64);
            }
            Ok(())
        }
        .await;
        if let Err(error) = result {
            let _ = writer.abort().await;
            return Err(error);
        }
        let written = writer
            .finish()
            .await
            .map_err(|error| describe(error, url))?;
        if written != len {
            return Err(RemoteError::Lost);
        }
        Ok(())
    }
}

fn kind(directory: bool, link: bool) -> EntryKind {
    if link {
        EntryKind::Link { is_dir: directory }
    } else if directory {
        EntryKind::Dir
    } else {
        EntryKind::File
    }
}

fn directory_entry(entry: DirectoryEntry) -> Entry {
    Entry::new(
        entry.name.clone(),
        kind(entry.is_directory, entry.is_link()),
        entry.size,
        entry.modified.to_system_time(),
        entry.attributes.0,
    )
    .with_created(entry.created.to_system_time())
}

fn file_entry(name: &str, info: FileInfo) -> Entry {
    Entry::new(
        name,
        kind(info.is_directory, info.is_link()),
        info.size,
        info.modified.to_system_time(),
        info.attributes.0,
    )
    .with_created(info.created.to_system_time())
}

fn describe(error: smb2::Error, url: &RemoteUrl) -> RemoteError {
    use smb2::ErrorKind;
    if let smb2::Error::Io(ref io) = error {
        match io.kind() {
            io::ErrorKind::ConnectionRefused
            | io::ErrorKind::NetworkUnreachable
            | io::ErrorKind::HostUnreachable => return RemoteError::Unreachable(url.host.clone()),
            io::ErrorKind::TimedOut => return RemoteError::Timeout,
            io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::BrokenPipe => return RemoteError::Lost,
            _ => {}
        }
    }
    match error.kind() {
        ErrorKind::AuthRequired | ErrorKind::GuestSessionRefused => {
            if url.user.is_some() {
                RemoteError::LoginFailed
            } else {
                RemoteError::NeedsLogin
            }
        }
        ErrorKind::AccessDenied => RemoteError::Denied,
        ErrorKind::NotFound => RemoteError::NotFound,
        ErrorKind::AlreadyExists => RemoteError::Exists,
        ErrorKind::ConnectionLost | ErrorKind::SessionExpired => RemoteError::Lost,
        ErrorKind::TimedOut => RemoteError::Timeout,
        ErrorKind::Cancelled => RemoteError::Cancelled,
        ErrorKind::TooLarge => RemoteError::TooLarge,
        _ => RemoteError::Server(error.to_string()),
    }
}

#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod tests;
