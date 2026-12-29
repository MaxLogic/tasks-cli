use crate::{
    remote::export::{ExportFrame, CHUNK_BYTES},
    store::Store,
    AppError,
};
use axum::body::Bytes;
use base64::{engine::general_purpose::STANDARD, Engine};
use http_body_util::channel::Sender;
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    sync::Arc,
    time::{Duration, Instant},
};

pub(crate) enum Source {
    Postgres(Box<postgres::Client>),
    Local(Box<Store>),
}

pub(crate) struct ExportWriter {
    sender: Sender<Bytes, std::io::Error>,
    runtime: tokio::runtime::Handle,
    started: Instant,
    digest: Sha256,
    count: u64,
    permit: Arc<tokio::sync::OwnedSemaphorePermit>,
    buffer: Vec<u8>,
    released: Arc<tokio::sync::Notify>,
}
impl ExportWriter {
    pub fn new(
        sender: Sender<Bytes, std::io::Error>,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> Self {
        Self {
            sender,
            runtime: tokio::runtime::Handle::current(),
            started: Instant::now(),
            digest: Sha256::new(),
            count: 0,
            permit: Arc::new(permit),
            buffer: Vec::with_capacity(CHUNK_BYTES),
            released: Arc::new(tokio::sync::Notify::new()),
        }
    }
    fn flush_buffer(&mut self) -> std::io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let encoded = STANDARD.encode(&self.buffer);
        self.digest.update(&self.buffer);
        self.count = self
            .count
            .checked_add(self.buffer.len() as u64)
            .ok_or_else(|| std::io::Error::other("export byte count exceeds its range"))?;
        self.buffer.clear();
        self.send(ExportFrame::Chunk { data: encoded })
    }
    fn send(&mut self, frame: ExportFrame) -> std::io::Result<()> {
        let mut bytes = serde_json::to_vec(&frame).map_err(std::io::Error::other)?;
        bytes.push(b'\n');
        let remaining = Duration::from_secs(300)
            .saturating_sub(self.started.elapsed())
            .min(Duration::from_secs(15));
        if remaining.is_zero() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "export stream deadline exceeded",
            ));
        }
        self.runtime
            .block_on(async {
                tokio::time::timeout(
                    remaining,
                    self.sender
                        .send_data(super::transport::TransferBytes::frame(
                            bytes,
                            &self.permit,
                            &self.released,
                        )),
                )
                .await
            })
            .map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "export stream deadline exceeded",
                )
            })?
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::BrokenPipe, "export client disconnected")
            })
    }
    pub fn run(
        mut self,
        server: &super::OwnedServer,
        project_id: uuid::Uuid,
        source: Source,
    ) -> Result<(), AppError> {
        let result = (|| {
            self.send(ExportFrame::Begin {
                protocol_version: 1,
                project_id,
            })?;
            let task_count = match source {
                Source::Postgres(mut db) => server
                    .pg
                    .as_ref()
                    .ok_or_else(|| AppError::Database("missing export authority".into()))?
                    .write_markdown(&mut db, server.server_id(), project_id, &mut self)?,
                Source::Local(mut store) => store.write_markdown(&mut self)?,
            };
            self.flush_buffer()?;
            let sha256 = crate::format_hash(&self.digest.clone().finalize());
            self.send(ExportFrame::End {
                task_count: task_count as u64,
                byte_count: self.count,
                sha256,
            })?;
            Ok(())
        })();
        if result.is_err() {
            self.sender
                .abort(std::io::Error::other("export stream did not complete"));
            return result;
        }
        self.drain(Duration::from_secs(300))
    }

    fn drain(self, maximum: Duration) -> Result<(), AppError> {
        // Hyper can still hold the final frames while a socket is blocked.
        // Close the queue and wait for them under the same deadlines.
        drop(self.sender);
        while Arc::strong_count(&self.permit) > 1 {
            let remaining = maximum
                .saturating_sub(self.started.elapsed())
                .min(Duration::from_secs(15));
            if remaining.is_zero()
                || self
                    .runtime
                    .block_on(async {
                        tokio::time::timeout(remaining, self.released.notified()).await
                    })
                    .is_err()
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "export stream deadline exceeded",
                )
                .into());
            }
        }
        Ok(())
    }
}
impl Write for ExportWriter {
    fn write(&mut self, mut bytes: &[u8]) -> std::io::Result<usize> {
        let total = bytes.len();
        while !bytes.is_empty() {
            let space = CHUNK_BYTES.saturating_sub(self.buffer.len());
            if space == 0 {
                self.flush_buffer()?;
                continue;
            }
            if self.buffer.is_empty() && bytes.len() >= CHUNK_BYTES {
                let (chunk, rest) = bytes.split_at(CHUNK_BYTES);
                self.send(ExportFrame::Chunk {
                    data: STANDARD.encode(chunk),
                })?;
                self.digest.update(chunk);
                self.count = self
                    .count
                    .checked_add(chunk.len() as u64)
                    .ok_or_else(|| std::io::Error::other("export byte count exceeds its range"))?;
                bytes = rest;
            } else {
                let take = bytes.len().min(space);
                self.buffer.extend_from_slice(&bytes[..take]);
                bytes = &bytes[take..];
                if self.buffer.len() == CHUNK_BYTES {
                    self.flush_buffer()?;
                }
            }
        }
        Ok(total)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.flush_buffer()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn queued_terminal_frames_retain_admission_after_the_producer_finishes() {
        let semaphore = Arc::new(tokio::sync::Semaphore::new(1));
        let permit = semaphore.clone().try_acquire_owned().unwrap();
        let (sender, body) = http_body_util::channel::Channel::<Bytes, std::io::Error>::new(2);
        tokio::task::spawn_blocking(move || {
            let mut writer = ExportWriter::new(sender, permit);
            writer
                .send(ExportFrame::Begin {
                    protocol_version: 1,
                    project_id: uuid::Uuid::new_v4(),
                })
                .unwrap();
            writer
                .send(ExportFrame::End {
                    task_count: 0,
                    byte_count: 0,
                    sha256: crate::markdown::sha256(&[]),
                })
                .unwrap();
        })
        .await
        .unwrap();
        assert_eq!(semaphore.available_permits(), 0);
        drop(body);
        assert_eq!(semaphore.available_permits(), 1);
    }

    #[tokio::test]
    async fn queued_terminal_frame_obeys_the_remaining_stream_deadline() {
        let semaphore = Arc::new(tokio::sync::Semaphore::new(1));
        let permit = semaphore.clone().try_acquire_owned().unwrap();
        let (sender, body) = http_body_util::channel::Channel::<Bytes, std::io::Error>::new(2);
        let result = tokio::task::spawn_blocking(move || {
            let mut writer = ExportWriter::new(sender, permit);
            writer
                .send(ExportFrame::End {
                    task_count: 0,
                    byte_count: 0,
                    sha256: crate::markdown::sha256(&[]),
                })
                .unwrap();
            writer.drain(Duration::from_millis(50))
        })
        .await
        .unwrap();
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("deadline exceeded"));
        assert_eq!(semaphore.available_permits(), 0);
        drop(body);
        assert_eq!(semaphore.available_permits(), 1);
    }

    #[tokio::test]
    async fn buffered_writer_coalesces_small_writes_and_preserves_exact_digest() {
        use http_body_util::BodyExt;
        let semaphore = Arc::new(tokio::sync::Semaphore::new(1));
        let permit = semaphore.clone().try_acquire_owned().unwrap();
        let (sender, mut body) = http_body_util::channel::Channel::<Bytes, std::io::Error>::new(8);
        let expected: Vec<u8> = (0..5000u32)
            .flat_map(|i| format!("line {i:04} markdown payload\n").into_bytes())
            .collect();
        let expected_clone = expected.clone();
        let producer = tokio::task::spawn_blocking(move || {
            let mut writer = ExportWriter::new(sender, permit);
            for chunk in expected_clone.chunks(17) {
                writer.write_all(chunk).unwrap();
            }
            writer.flush().unwrap();
            let sha = crate::format_hash(&writer.digest.clone().finalize());
            writer
                .send(ExportFrame::End {
                    task_count: 1,
                    byte_count: writer.count,
                    sha256: sha,
                })
                .unwrap();
        });
        let mut raw = Vec::new();
        while let Some(frame) = body.frame().await {
            if let Ok(data) = frame.unwrap().into_data() {
                raw.extend_from_slice(&data);
            }
        }
        producer.await.unwrap();
        let mut decoded = Vec::new();
        let mut chunk_frames = 0usize;
        let mut end_sha = String::new();
        for line in raw.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            match serde_json::from_slice::<ExportFrame>(line).unwrap() {
                ExportFrame::Chunk { data } => {
                    chunk_frames += 1;
                    decoded.extend_from_slice(&STANDARD.decode(data).unwrap());
                }
                ExportFrame::End {
                    byte_count, sha256, ..
                } => {
                    assert_eq!(byte_count, expected.len() as u64);
                    end_sha = sha256;
                }
                ExportFrame::Begin { .. } => {}
            }
        }
        assert_eq!(decoded, expected);
        assert_eq!(end_sha, crate::markdown::sha256(&expected));
        // 130 KiB payload should emit ~8-9 buffered 16 KiB chunks, not ~7,600.
        assert!(
            chunk_frames <= 12,
            "expected coalesced chunks, got {chunk_frames}"
        );
    }
}
