use crate::i18n::tr;

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::sync::Mutex;

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;

use super::download::DownloadWriter;
use super::operations::{EXTENDED, EXTENDED_REPLY, OPEN};
use super::{
    CLOSE, DOWNLOAD_WINDOW, EOF, HANDLE, LIMITS_EXTENSION, MAX_PACKET, Response, STATUS, Sftp,
    TransferProgress, invalid, network_timeout,
};

const READ: u8 = 5;
const DATA: u8 = 103;
pub(super) const OPEN_READ: [u8; 8] = [0, 0, 0, 1, 0, 0, 0, 0];
pub(super) const DEFAULT_READ_SIZE: u32 = 32 * 1024;
const MAX_PENDING_READS: usize = 512;
const REFILL_READS: usize = 8;

struct ReadRange {
    offset: u64,
    length: u32,
}

pub(super) enum ReadDestination<'a> {
    Download(&'a mut DownloadWriter, &'a Mutex<TransferProgress>),
    Memory {
        bytes: &'a mut Vec<u8>,
        limit: usize,
    },
}

#[derive(Default)]
struct ReadStream {
    size_hint: Option<u64>,
    next: u64,
    written: u64,
    eof: Option<u64>,
    previous_short: Option<u32>,
    // Short replies can arrive in any order. Keep the missing intervals separate
    // from the received data so a later gap can be filled before the first one.
    gaps: BTreeMap<u64, u64>,
    ready: HashMap<u64, Response>,
}

impl ReadStream {
    fn next_range(&mut self, chunk: u32, available: u32) -> io::Result<Option<ReadRange>> {
        while let Some((offset, end)) = self.gaps.pop_first() {
            let end = self.eof.map_or(end, |eof| eof.min(end));
            if offset >= end {
                continue;
            }
            let length = (end - offset).min(u64::from(chunk.min(available))) as u32;
            let next = offset + u64::from(length);
            if next < end {
                self.gaps.insert(next, end);
            }
            return Ok(Some(ReadRange { offset, length }));
        }
        if self.eof.is_some() || self.size_hint.is_some_and(|size| self.next > size) {
            return Ok(None);
        }
        let offset = self.next;
        // Always request EOF, even for empty files. A one-byte probe lets a whole
        // batch of small files share the window without trusting stale sizes.
        let length = self.size_hint.map_or(chunk, |size| {
            (size - offset).clamp(1, u64::from(chunk)) as u32
        });
        // The negotiated chunk need not divide the window evenly. Avoid a tiny
        // extra request at the end of every refill.
        if length > available {
            return Ok(None);
        }
        self.next = offset
            .checked_add(u64::from(length))
            .ok_or_else(|| invalid(tr("Remote file is too large")))?;
        Ok(Some(ReadRange { offset, length }))
    }

    fn record_data(&mut self, range: &ReadRange, length: u32) -> io::Result<()> {
        if length == 0 || length > range.length {
            return Err(invalid(tr("Invalid SFTP file data")));
        }
        let end = range.offset + u64::from(length);
        if self.eof.is_some_and(|eof| end > eof) {
            return Err(invalid(tr("SFTP sent file data past EOF")));
        }
        if self.size_hint == Some(range.offset) {
            self.size_hint = None;
        }
        if length < range.length {
            let requested_end = range.offset + u64::from(range.length);
            if requested_end == self.next && self.eof.is_none() {
                self.next = end;
            } else {
                self.gaps.insert(end, requested_end);
            }
        }
        Ok(())
    }
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> Sftp<R, W> {
    // Piggyback negotiation on the first lookup (or the editor's OPEN).
    pub(super) async fn request_with_read_limits<'a>(
        &mut self,
        requests: impl Iterator<Item = (u8, &'a [u8], &'a [u8])>,
    ) -> io::Result<(usize, Vec<Response>)> {
        if !std::mem::take(&mut self.limits_extension) {
            return Ok((usize::MAX, self.request_group(requests).await?));
        }
        let limits = (EXTENDED, LIMITS_EXTENSION, &[][..]);
        let mut replies = self
            .request_group(std::iter::once(limits).chain(requests))
            .await?;
        let response = replies.remove(0);
        let mut handles = usize::MAX;
        if response.kind != STATUS {
            let mut limits = response.expect(EXTENDED_REPLY)?;
            let max_packet = u64::from_be_bytes(limits.take(8)?.try_into().unwrap());
            let max_read = u64::from_be_bytes(limits.take(8)?.try_into().unwrap());
            let mut read_size = (MAX_PACKET - 9) as u64;
            if max_packet != 0 {
                // Allow for the length, type, request ID and data string length.
                read_size = read_size.min(max_packet.saturating_sub(13));
            }
            if max_read != 0 {
                read_size = read_size.min(max_read);
            }
            if read_size == 0 {
                return Err(invalid(tr("Invalid SFTP read limit")));
            }
            self.download_read_size = read_size as u32;
            if limits.0.len() >= 16 {
                limits.take(8)?; // Maximum write size
                let count = u64::from_be_bytes(limits.take(8)?.try_into().unwrap());
                if count > 0 {
                    handles = usize::try_from(count).unwrap_or(usize::MAX);
                }
            }
        }
        Ok((handles, replies))
    }

    pub(super) async fn read_file_bytes(
        &mut self,
        path: &[u8],
        size_hint: Option<u64>,
        limit: usize,
    ) -> io::Result<Vec<u8>> {
        let request = (OPEN, path, OPEN_READ.as_slice());
        let (_, replies) = self
            .request_with_read_limits(std::iter::once(request))
            .await?;
        let handle = replies[0].expect(HANDLE)?.string()?.to_vec();
        let mut bytes = Vec::new();
        let read = self
            .read_files(
                std::slice::from_ref(&handle),
                &[size_hint],
                ReadDestination::Memory {
                    bytes: &mut bytes,
                    limit,
                },
            )
            .await;
        let closed = if self.is_synchronized() {
            self.request(CLOSE, &handle)
                .await
                .and_then(|response| response.check_status())
        } else {
            Ok(())
        };
        read?;
        closed?;
        Ok(bytes)
    }

    pub(super) async fn read_files(
        &mut self,
        handles: &[Vec<u8>],
        sizes: &[Option<u64>],
        mut destination: ReadDestination<'_>,
    ) -> io::Result<Vec<u64>> {
        let window = match &destination {
            ReadDestination::Download(..) => DOWNLOAD_WINDOW,
            ReadDestination::Memory { .. } => DEFAULT_READ_SIZE * REFILL_READS as u32,
        };
        let mut streams: Vec<_> = sizes
            .iter()
            .map(|&size_hint| ReadStream {
                size_hint,
                ..ReadStream::default()
            })
            .collect();
        let mut chunk = self.download_read_size;
        let mut probing = !self.download_read_probed
            && chunk > DEFAULT_READ_SIZE
            && sizes.len() == 1
            && sizes[0].is_none_or(|size| size > u64::from(chunk));
        let mut pending = HashMap::new();
        let mut batch = Vec::new();
        let mut buffer = Vec::new();
        let mut reserved = 0u32;
        let mut buffered = 0usize;
        let mut cursor = 0;
        let mut can_schedule = true;

        loop {
            // Both unanswered requests and reordered data consume the same byte
            // budget. Never multiply the window by the number of open files.
            let available = window - reserved;
            let slots = MAX_PENDING_READS.saturating_sub(pending.len() + buffered);
            let refill = REFILL_READS.min((window / chunk).max(1) as usize);
            if pending.is_empty()
                || (can_schedule && slots >= refill && available / chunk >= refill as u32)
            {
                let mut idle = 0;
                // If all slots hold reordered packets, allow the leading gap to
                // make progress within the remaining byte budget.
                let count = if probing { 1 } else { slots.max(1) };
                for _ in 0..count {
                    if reserved == window {
                        break;
                    }
                    while idle < streams.len() {
                        let index = cursor;
                        cursor = (cursor + 1) % streams.len();
                        if let Some(range) = streams[index].next_range(chunk, window - reserved)? {
                            let id = self.queue_read(&mut batch, &handles[index], &range)?;
                            reserved += range.length;
                            pending.insert(id, (index, range));
                            idle = 0;
                            break;
                        }
                        idle += 1;
                    }
                    if idle == streams.len() {
                        can_schedule = window - reserved < chunk;
                        break;
                    }
                }
            }
            if pending.is_empty() {
                self.synchronized = true;
                return streams
                    .into_iter()
                    .map(|stream| {
                        if stream.eof == Some(stream.written) && stream.ready.is_empty() {
                            Ok(stream.written)
                        } else {
                            Err(invalid(tr("Incomplete SFTP file download")))
                        }
                    })
                    .collect();
            }
            if !batch.is_empty() {
                self.synchronized = false;
                timeout(network_timeout(), self.writer.write_all(&batch)).await??;
                batch.clear();
            }
            let packet = std::mem::take(&mut buffer);
            let response = timeout(network_timeout(), self.receive_into(packet)).await??;
            let (index, range) = pending
                .remove(&response.id())
                .ok_or_else(|| invalid(tr("Unexpected SFTP response ID")))?;
            let stream = &mut streams[index];
            reserved -= range.length;
            if response.kind == STATUS && response.status()?.0 == EOF {
                if stream.written > range.offset {
                    return Err(invalid(tr("SFTP sent file data past EOF")));
                }
                stream.eof = Some(stream.eof.map_or(range.offset, |end| end.min(range.offset)));
                buffer = response.packet;
                probing = false;
                continue;
            }
            let actual = response.expect(DATA)?.string()?.len() as u32;
            if stream.size_hint == Some(range.offset) || actual < range.length {
                can_schedule = true;
            }
            stream.record_data(&range, actual)?;
            // A lone short tail must not reduce the read limit of unrelated
            // files. Confirm a cap on the same stream before caching it.
            if stream.previous_short == Some(actual) && (actual < range.length || actual == chunk) {
                chunk = chunk.min(actual);
                self.download_read_size = chunk;
                self.download_read_probed = true;
                stream.previous_short = None;
            } else if actual < range.length {
                if probing {
                    chunk = actual.max(DEFAULT_READ_SIZE);
                }
                stream.previous_short = Some(actual);
            } else if actual == self.download_read_size {
                self.download_read_probed = true;
                stream.previous_short = None;
            }
            probing = false;
            reserved += actual;
            buffered += 1;
            stream.ready.insert(range.offset, response);
            while let Some(response) = stream.ready.remove(&stream.written) {
                let data = response.expect(DATA)?.string()?;
                let end = stream.written + data.len() as u64;
                if stream.eof.is_some_and(|eof| end > eof) {
                    return Err(invalid(tr("SFTP sent file data past EOF")));
                }
                match &mut destination {
                    ReadDestination::Download(file, progress) => {
                        file.write(index, data).await?;
                        let mut progress = progress.lock().unwrap();
                        progress.bytes = progress.bytes.saturating_add(data.len() as u64);
                    }
                    ReadDestination::Memory { bytes, limit } => {
                        if end > *limit as u64 {
                            // Drain the bounded read window so callers can close and clean up.
                            while !pending.is_empty() {
                                let response = timeout(network_timeout(), self.receive()).await??;
                                if pending.remove(&response.id()).is_none() {
                                    return Err(invalid(tr("Unexpected SFTP response ID")));
                                }
                            }
                            self.synchronized = true;
                            return Err(io::Error::new(
                                io::ErrorKind::FileTooLarge,
                                tr(
                                    "The remote file exceeds the read limit. Use Download to save a copy.",
                                ),
                            ));
                        }
                        bytes.extend_from_slice(data);
                    }
                }
                reserved -= data.len() as u32;
                buffered -= 1;
                buffer = response.packet;
                stream.written = end;
            }
        }
    }

    fn queue_read(
        &mut self,
        batch: &mut Vec<u8>,
        handle: &[u8],
        range: &ReadRange,
    ) -> io::Result<u32> {
        let mut read = [0; 12];
        read[..8].copy_from_slice(&range.offset.to_be_bytes());
        read[8..].copy_from_slice(&range.length.to_be_bytes());
        self.queue_request(batch, READ, handle, &read)
    }
}
