use crate::i18n::tr;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::File;
use std::io::{self, ErrorKind, Read};
use std::sync::Mutex;

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinError, JoinSet};
use tokio::time::timeout;

use super::super::operations::OPEN;
use super::super::{CLOSE, HANDLE, Sftp, TransferProgress, invalid, join, network_timeout};
use super::{
    OPEN_UPLOAD, UploadFile, UploadLimits, WRITE, check_cancelled, local_error, upload_cancelled,
    write_header,
};

const UPLOAD_WINDOW: usize = 16 * 1024 * 1024;
const MAX_PENDING_REQUESTS: usize = 512;
const REFILL_REQUESTS: usize = 8;
const LOOKAHEAD_FILES: usize = 32;
const PREFETCH_BYTES: usize = 16 * 1024 * 1024;
const LOCAL_READ_SIZE: usize = 1024 * 1024;
const LOCAL_READERS: usize = 4;
const SEND_SIZE: usize = 1024 * 1024;

struct Block {
    data: Box<[u8]>,
    length: usize,
    position: usize,
    next: Option<File>,
}

impl Block {
    fn read(mut file: File, capacity: usize) -> io::Result<Self> {
        let mut data = vec![0; capacity].into_boxed_slice();
        let mut length = 0;
        while length < capacity {
            match file.read(&mut data[length..]) {
                Ok(0) => break,
                Ok(n) => length += n,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(Self {
            data,
            length,
            position: 0,
            next: (length == capacity).then_some(file),
        })
    }
}

enum Local {
    Waiting(Option<File>),
    Reading,
    Ready(Block),
    Eof,
}

enum Remote {
    Queued,
    Opening,
    Open { handle: Vec<u8>, chunk: usize },
    Closing,
}

struct Stream {
    local: Local,
    remote: Remote,
    offset: u64,
    writes: usize,
}

enum Request {
    Open(usize),
    Write(usize, usize),
    Close(usize),
}

struct Reply {
    id: u32,
    // Only OPEN returns a handle. Parse STATUS immediately to reuse the packet buffer.
    result: io::Result<Option<Vec<u8>>>,
}

pub(super) struct UploadPipeline<'a> {
    files: &'a [UploadFile],
    limits: &'a UploadLimits,
    progress: &'a Mutex<TransferProgress>,
    // Keys are stable file indices. Only the first 'handles' entries may own a remote handle.
    streams: BTreeMap<usize, Stream>,
    next: usize,
    reads: JoinSet<io::Result<(usize, Block)>>,
    reserved: usize,
    ready: VecDeque<usize>,
    pending: HashMap<u32, Request>,
    in_flight: usize,
    failure: Option<io::Error>,
}

impl<'a> UploadPipeline<'a> {
    pub(super) fn new(
        files: &'a [UploadFile],
        limits: &'a UploadLimits,
        progress: &'a Mutex<TransferProgress>,
    ) -> Self {
        Self {
            files,
            limits,
            progress,
            streams: BTreeMap::new(),
            next: 0,
            reads: JoinSet::new(),
            reserved: 0,
            ready: VecDeque::new(),
            pending: HashMap::new(),
            in_flight: 0,
            failure: None,
        }
    }

    fn prefetch(&mut self) {
        // Limit lookahead by both file count (including empty files) and bytes.
        while self.next < self.files.len()
            && self.streams.len() < self.limits.handles + LOOKAHEAD_FILES
        {
            self.streams.insert(
                self.next,
                Stream {
                    local: Local::Waiting(None),
                    remote: Remote::Queued,
                    offset: 0,
                    writes: 0,
                },
            );
            self.next += 1;
        }
        for (slot, (&index, stream)) in self.streams.iter_mut().enumerate() {
            if self.reads.len() == LOCAL_READERS {
                break;
            }
            let Local::Waiting(source) = &mut stream.local else {
                continue;
            };
            let file = &self.files[index];
            // Once OPEN gives us the actual handle length, align subsequent full
            // reads to WRITE boundaries instead of sending a tiny tail every MiB.
            let limit = match &stream.remote {
                Remote::Open { chunk, .. } => LOCAL_READ_SIZE / *chunk * *chunk,
                _ => LOCAL_READ_SIZE,
            };
            // Probe past the scanned size. Growth continues on the same file descriptor.
            let capacity = file.size.checked_sub(stream.offset).map_or(limit, |left| {
                left.saturating_add(1).min(limit as u64) as usize
            });
            // Lookahead must never prevent an active large file from reading its next block.
            let spare = if slot < self.limits.handles {
                0
            } else {
                LOCAL_READ_SIZE
            };
            if self.reserved + capacity + spare > PREFETCH_BYTES {
                continue;
            }
            self.reserved += capacity;
            let path = file.local.clone();
            let source = source.take();
            stream.local = Local::Reading;
            self.reads.spawn_blocking(move || {
                source
                    .map_or_else(|| File::open(&path), Ok)
                    .and_then(|file| Block::read(file, capacity))
                    .map(|block| (index, block))
                    .map_err(|error| local_error(&path, error))
            });
        }
    }

    // Called while the server prepares the staging tree. Dropping this future leaves
    // all outstanding reads in the same JoinSet for the transfer loop to consume.
    async fn warm_up(&mut self) {
        while let Some(read) = self.reads.join_next().await {
            self.finish_read(read);
            if self.failure.is_some() {
                break;
            }
            self.prefetch();
        }
    }

    fn finish_read(&mut self, read: Result<io::Result<(usize, Block)>, JoinError>) {
        let (index, block) = match read.map_err(io::Error::other).and_then(|result| result) {
            Ok(result) => result,
            Err(error) => {
                self.failure.get_or_insert(error);
                return;
            }
        };
        let stream = self.streams.get_mut(&index).unwrap();
        if block.next.is_none() {
            let scanned = self.files[index].size;
            let actual = stream.offset + block.length as u64;
            if scanned != actual {
                self.progress
                    .lock()
                    .unwrap()
                    .replace_file_size(Some(scanned), Some(actual));
            }
        }
        if block.length == 0 {
            self.reserved -= block.data.len();
            stream.local = Local::Eof;
        } else {
            stream.local = Local::Ready(block);
            if matches!(stream.remote, Remote::Open { .. }) {
                self.ready.push_back(index);
            }
        }
    }

    fn acknowledge(&mut self, reply: Reply) -> io::Result<()> {
        let request = self
            .pending
            .remove(&reply.id)
            .ok_or_else(|| invalid(tr("Unexpected SFTP upload response ID")))?;
        let (index, result) = match request {
            Request::Open(index) => {
                let stream = self.streams.get_mut(&index).unwrap();
                let result = reply.result.and_then(|handle| {
                    let handle = handle.ok_or_else(|| invalid(tr("Missing SFTP upload handle")))?;
                    let chunk = self.limits.write_size(&handle);
                    // Keep the handle for CLOSE even when the server's limit is invalid.
                    stream.remote = Remote::Open {
                        handle,
                        chunk: chunk.as_ref().copied().unwrap_or(0),
                    };
                    chunk?;
                    if matches!(stream.local, Local::Ready(_)) {
                        self.ready.push_back(index);
                    }
                    Ok(())
                });
                (index, result)
            }
            Request::Write(index, length) => {
                self.in_flight -= length;
                self.streams.get_mut(&index).unwrap().writes -= 1;
                let result = reply.status().map(|()| {
                    let mut progress = self.progress.lock().unwrap();
                    progress.bytes = progress.bytes.saturating_add(length as u64);
                });
                (index, result)
            }
            Request::Close(index) => {
                self.streams.remove(&index);
                (index, reply.status())
            }
        };
        if let Err(error) = result {
            self.failure
                .get_or_insert_with(|| local_error(&self.files[index].local, error));
        }
        Ok(())
    }

    fn queue_packets<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
        &mut self,
        staging: &[u8],
        next_id: &mut u32,
        packets: &mut Vec<u8>,
    ) -> io::Result<()> {
        let mut attributes = [0; 8];
        attributes[..4].copy_from_slice(&OPEN_UPLOAD.to_be_bytes());
        // Reserve a slot from OPEN until the server acknowledges CLOSE. Never wait for
        // unrelated files, and continue closing successful opens after an error.
        for (&index, stream) in self.streams.iter_mut().take(self.limits.handles) {
            if self.pending.len() == MAX_PENDING_REQUESTS || packets.len() >= SEND_SIZE {
                break;
            }
            let id = *next_id;
            let request = match &stream.remote {
                Remote::Queued if self.failure.is_none() => {
                    let path = join(staging, &self.files[index].relative);
                    if let Err(error) =
                        Sftp::<R, W>::append_packet(packets, OPEN, id, Some(&path), &[&attributes])
                    {
                        self.failure = Some(error);
                        continue;
                    }
                    stream.remote = Remote::Opening;
                    Request::Open(index)
                }
                Remote::Open { handle, .. }
                    if stream.writes == 0
                        && (self.failure.is_some() || matches!(stream.local, Local::Eof)) =>
                {
                    Sftp::<R, W>::append_packet(packets, CLOSE, id, Some(handle), &[])?;
                    stream.remote = Remote::Closing;
                    Request::Close(index)
                }
                _ => continue,
            };
            self.pending.insert(id, request);
            *next_id = id.wrapping_add(1);
        }

        // Near saturation, collect several acknowledgements before refilling instead
        // of calling write_all for each WRITE. Never delay OPEN or CLOSE for this.
        if packets.is_empty()
            && (self.pending.len() > MAX_PENDING_REQUESTS - REFILL_REQUESTS
                || self.in_flight > UPLOAD_WINDOW - SEND_SIZE)
        {
            return Ok(());
        }

        // Pack ready data across files into the same SSH write as control requests.
        // Rotate after each SFTP packet so large files cannot monopolize the window.
        while self.failure.is_none()
            && self.pending.len() < MAX_PENDING_REQUESTS
            && packets.len() < SEND_SIZE
        {
            let Some(&index) = self.ready.front() else {
                break;
            };
            let stream = self.streams.get_mut(&index).unwrap();
            let (Remote::Open { handle, chunk }, Local::Ready(block)) =
                (&stream.remote, &mut stream.local)
            else {
                unreachable!("Only opened files with buffered data can be ready");
            };
            let length = (*chunk).min(block.length - block.position);
            if self.in_flight + length > UPLOAD_WINDOW {
                break;
            }
            let id = *next_id;
            let header = write_header(stream.offset, length);
            let bytes = &block.data[block.position..block.position + length];
            Sftp::<R, W>::append_packet(packets, WRITE, id, Some(handle), &[&header, bytes])?;
            self.pending.insert(id, Request::Write(index, length));
            *next_id = id.wrapping_add(1);
            self.in_flight += length;
            stream.writes += 1;
            stream.offset += length as u64;
            block.position += length;
            self.ready.pop_front();
            if block.position == block.length {
                self.reserved -= block.data.len();
                stream.local = match block.next.take() {
                    Some(file) => Local::Waiting(Some(file)),
                    None => Local::Eof,
                };
            } else {
                self.ready.push_back(index);
            }
        }
        Ok(())
    }

    pub(super) async fn run<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
        mut self,
        sftp: &mut Sftp<R, W>,
        staging: &[u8],
        directories: &[Vec<Vec<u8>>],
        cancelled: &mut oneshot::Receiver<()>,
    ) -> io::Result<()> {
        check_cancelled(cancelled)?;
        self.prefetch();
        if !directories.is_empty() {
            let create = sftp.create_upload_directories(staging, directories, cancelled);
            tokio::pin!(create);
            tokio::select! {
                result = &mut create => result?,
                _ = self.warm_up() => create.await?,
            }
        }
        if self.files.is_empty() {
            return Ok(());
        }
        if let Some(error) = self.failure.take() {
            return Err(error);
        }
        check_cancelled(cancelled)?;
        let Sftp {
            reader,
            writer,
            next_id,
            synchronized,
            ..
        } = sftp;
        // Both queues are bounded by the pending request table. Keep the reader running
        // during write_all: SSH flow control can block either direction independently.
        let (sent, mut counts) = mpsc::unbounded_channel::<usize>();
        let (responses, mut replies) = mpsc::unbounded_channel();
        let receive = async move {
            let mut packet = Vec::new();
            while let Some(count) = counts.recv().await {
                for _ in 0..count {
                    let response =
                        timeout(network_timeout(), Sftp::<R, W>::read_packet(reader, packet))
                            .await??;
                    let id = response.id();
                    let result = if response.kind == HANDLE {
                        response
                            .expect(HANDLE)
                            .and_then(|mut payload| payload.string())
                            .map(|handle| Some(handle.to_vec()))
                    } else {
                        response.check_status().map(|()| None)
                    };
                    packet = response.packet;
                    responses
                        .send(Reply { id, result })
                        .map_err(|_| io::Error::other(tr("Upload scheduler stopped")))?;
                }
            }
            Ok::<_, io::Error>(())
        };
        let schedule = async move {
            let mut packets = Vec::with_capacity(SEND_SIZE + 4096);
            loop {
                while let Ok(reply) = replies.try_recv() {
                    self.acknowledge(reply)?;
                }
                if self.failure.is_none() {
                    self.failure = check_cancelled(cancelled).err();
                }
                while self.failure.is_none()
                    && let Some(read) = self.reads.try_join_next()
                {
                    self.finish_read(read);
                }

                let before = self.pending.len();
                let was_draining = self.failure.is_some();
                self.queue_packets::<R, W>(staging, next_id, &mut packets)?;
                if self.failure.is_none() {
                    // Refill before awaiting the socket, including the next block of a large file.
                    self.prefetch();
                }
                if !packets.is_empty() {
                    *synchronized = false;
                    sent.send(self.pending.len() - before)
                        .map_err(|_| io::Error::other(tr("Upload receiver stopped")))?;
                    timeout(network_timeout(), writer.write_all(&packets)).await??;
                    packets.clear();
                    continue;
                }
                if self.pending.is_empty() {
                    *synchronized = true;
                    // An invalid OPEN path can fail partway through the control pass.
                    // Revisit earlier open handles before leaving the stream.
                    if !was_draining && self.failure.is_some() {
                        continue;
                    }
                    if let Some(error) = self.failure.take() {
                        return Err(error);
                    }
                    if self.streams.is_empty() {
                        return Ok(());
                    }
                }

                // Never cancel a partially read SFTP frame. After a logical error, stop
                // scheduling local work and drain all replies and CLOSEs before cleanup.
                tokio::select! {
                    _ = &mut *cancelled, if self.failure.is_none() => {
                        self.failure = Some(upload_cancelled());
                    }
                    Some(read) = self.reads.join_next(), if self.failure.is_none() && !self.reads.is_empty() => {
                        self.finish_read(read);
                    }
                    Some(reply) = replies.recv(), if !self.pending.is_empty() => {
                        self.acknowledge(reply)?;
                    }
                }
            }
        };
        tokio::try_join!(receive, schedule)?;
        Ok(())
    }
}

impl Reply {
    fn status(self) -> io::Result<()> {
        if self.result?.is_some() {
            return Err(invalid(tr("Expected an SFTP upload status")));
        }
        Ok(())
    }
}
