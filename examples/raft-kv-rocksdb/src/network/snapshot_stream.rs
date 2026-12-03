//! The wire format of one snapshot transfer: length-prefixed MessagePack messages.
//!
//! The first message is the `(vote, meta)` pair; every following message is one [`DirFrame`].
//!
//! No message may be longer than `MAX_MESSAGE_SIZE`, and the sender checks this limit as the
//! receiver does, so the sender fails on a message that the receiver would reject. `dir-transfer`
//! keeps chunks and file names short enough. The `(vote, meta)` pair grows with the membership,
//! and the manifest with the checkpoint's file count, so the sender encodes both before the
//! request starts.

use std::io;

use bytes::BufMut;
use bytes::Bytes;
use bytes::BytesMut;
use dir_transfer::DirFrame;
use dir_transfer::DirFrameProducer;
use dir_transfer::FrameSource;
use futures::StreamExt;
use futures::TryStreamExt;
use futures::stream;
use futures::stream::BoxStream;
use http_body_util::BodyDataStream;
use hyper::body::Incoming;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::AsyncReadExt;
use tokio::sync::oneshot;
use tokio_util::io::StreamReader;

/// Largest message that the sender sends and the receiver accepts: a `Chunk` frame of
/// `MAX_CHUNK_SIZE` bytes plus its envelope.
const MAX_MESSAGE_SIZE: usize = dir_transfer::MAX_CHUNK_SIZE + 1024;

/// Encode `message` as a big-endian `u32` byte count followed by its MessagePack bytes.
///
/// A message longer than `MAX_MESSAGE_SIZE` fails with `InvalidInput`, because the receiver
/// would reject it. `what` names the message in that error.
fn encode<T>(what: &str, message: &T) -> io::Result<Bytes>
where T: Serialize {
    let payload = rmp_serde::to_vec(message).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if payload.len() > MAX_MESSAGE_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{what} of {} bytes exceeds the receiver's limit of {MAX_MESSAGE_SIZE} bytes",
                payload.len()
            ),
        ));
    }
    let len = u32::try_from(payload.len()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    let mut buf = BytesMut::with_capacity(4 + payload.len());
    buf.put_u32(len);
    buf.put_slice(&payload);
    Ok(buf.freeze())
}

/// The request body of one transfer: `start`, then every frame `producer` yields.
///
/// `start` and the manifest, the first frame, are encoded before this returns, so that one too
/// large for the receiver fails before the request starts, not as an HTTP failure after part of
/// the body was sent.
///
/// `DirFrameProducer` is pull based, so the body reads the next frame only when the connection has
/// room for it; the receiver's pace limits the sender's.
///
/// The HTTP client reports a body error as a request error of its own. So a failure to read a
/// frame from the checkpoint is also sent to `read_failure`, for the sender to report as a storage
/// failure, even when this function returns it for the manifest; a failure to encode a frame is
/// not sent.
pub(super) async fn request_body<T>(
    start: &T,
    mut producer: DirFrameProducer,
    read_failure: oneshot::Sender<io::Error>,
) -> io::Result<reqwest::Body>
where
    T: Serialize,
{
    let start = encode("snapshot vote and meta", start)?;
    let mut read_failure = Some(read_failure);
    let manifest = next_message(&mut producer, &mut read_failure, "manifest").await?;

    let state = (producer, read_failure);
    let frames = stream::try_unfold(state, |(mut producer, mut read_failure)| async move {
        let message = next_message(&mut producer, &mut read_failure, "frame").await?;
        Ok::<_, io::Error>(message.map(|message| (message, (producer, read_failure))))
    });
    let first = [Some(start), manifest].into_iter().flatten().map(Ok::<_, io::Error>);
    let messages = stream::iter(first).chain(frames);
    Ok(reqwest::Body::wrap_stream(messages))
}

/// Read the next frame of `producer` and encode it; `None` follows the last frame.
///
/// A failure to read the checkpoint is also sent to `read_failure`, which it takes. `what` names
/// the frame in the error for one too large for the receiver.
async fn next_message(
    producer: &mut DirFrameProducer,
    read_failure: &mut Option<oneshot::Sender<io::Error>>,
    what: &str,
) -> io::Result<Option<Bytes>> {
    let frame = match producer.next_frame().await {
        Ok(Some(frame)) => frame,
        Ok(None) => return Ok(None),
        Err(error) => {
            let reported = io::Error::new(error.kind(), error.to_string());
            if let Some(read_failure) = read_failure.take() {
                read_failure.send(error).ok();
            }
            return Err(reported);
        }
    };
    encode(what, &frame).map(Some)
}

/// Reads the messages of one transfer from the request body.
pub(super) struct BodySource {
    reader: StreamReader<BoxStream<'static, io::Result<Bytes>>, Bytes>,
}

impl BodySource {
    pub(super) fn new(body: Incoming) -> Self {
        let data = BodyDataStream::new(body).map_err(io::Error::other);
        Self {
            reader: StreamReader::new(data.boxed()),
        }
    }

    /// Read the next message; a body that ends first fails with `UnexpectedEof`.
    pub(super) async fn recv<T>(&mut self) -> io::Result<T>
    where T: DeserializeOwned {
        let len = self.reader.read_u32().await? as usize;
        if len > MAX_MESSAGE_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("message of {len} bytes exceeds {MAX_MESSAGE_SIZE}"),
            ));
        }

        let mut payload = vec![0; len];
        self.reader.read_exact(&mut payload).await?;
        rmp_serde::from_slice(&payload).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

impl FrameSource for BodySource {
    async fn recv_frame(&mut self) -> io::Result<DirFrame> {
        self.recv().await
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use bytes::BufMut;
    use bytes::Bytes;
    use bytes::BytesMut;
    use dir_transfer::DirFrame;
    use dir_transfer::DirManifest;
    use dir_transfer::ManifestEntry;
    use dir_transfer::PROTOCOL_VERSION;
    use futures::StreamExt;
    use futures::stream;
    use tokio_util::io::StreamReader;

    use super::BodySource;
    use super::MAX_MESSAGE_SIZE;
    use super::encode;

    /// The error of these tests. The Jepsen app compiles this module too, and has no `anyhow`.
    type BoxError = Box<dyn std::error::Error>;

    /// A manifest whose MessagePack encoding is `size` bytes long.
    fn manifest_of_encoded_size(size: usize) -> Result<DirFrame, BoxError> {
        let manifest = |files: Vec<ManifestEntry>| {
            DirFrame::Manifest(DirManifest {
                format_version: PROTOCOL_VERSION,
                files,
            })
        };

        // A name of 32 to 255 bytes has a 2-byte header, so one more byte of name is one more
        // byte of encoding.
        let mut files: Vec<ManifestEntry> = (0..size / 256)
            .map(|i| ManifestEntry {
                name: format!("{i:0>200}"),
                size: 0,
            })
            .collect();
        let mut missing = size - rmp_serde::to_vec(&manifest(files.clone()))?.len();
        for entry in &mut files {
            let added = missing.min(55);
            entry.name.push_str(&"x".repeat(added));
            missing -= added;
        }

        let frame = manifest(files);
        assert_eq!(size, rmp_serde::to_vec(&frame)?.len());
        Ok(frame)
    }

    /// A chunk whose MessagePack encoding is `size` bytes long.
    fn chunk_of_encoded_size(size: usize) -> Result<DirFrame, BoxError> {
        // Data of 64 KiB or more has a 5-byte header, so every such chunk has the same envelope.
        let envelope = rmp_serde::to_vec(&DirFrame::Chunk { data: vec![0; 1 << 16] })?.len() - (1 << 16);
        let frame = DirFrame::Chunk {
            data: vec![0; size - envelope],
        };
        assert_eq!(size, rmp_serde::to_vec(&frame)?.len());
        Ok(frame)
    }

    /// A source that reads `wire` as the whole request body.
    fn body_source(wire: Bytes) -> BodySource {
        let data = stream::iter([Ok(wire)]);
        BodySource {
            reader: StreamReader::new(data.boxed()),
        }
    }

    /// The sender encodes exactly the messages that the receiver accepts.
    #[tokio::test]
    async fn test_sender_and_receiver_share_the_size_limit() -> Result<(), BoxError> {
        let cases = [
            (
                "manifest",
                manifest_of_encoded_size(MAX_MESSAGE_SIZE)?,
                manifest_of_encoded_size(MAX_MESSAGE_SIZE + 1)?,
            ),
            (
                "chunk",
                chunk_of_encoded_size(MAX_MESSAGE_SIZE)?,
                chunk_of_encoded_size(MAX_MESSAGE_SIZE + 1)?,
            ),
        ];

        for (what, largest, too_large) in cases {
            tracing::info!(what, MAX_MESSAGE_SIZE, "Encode and receive a message at the limit");
            {
                let wire = encode(what, &largest)?;
                let received: DirFrame = body_source(wire).recv().await?;
                assert_eq!(largest, received, "{what}");
            }

            tracing::info!(what, "Refuse a message one byte over the limit, as the receiver does");
            {
                let error = encode(what, &too_large).err().ok_or_else(|| format!("{what} is encoded"))?;
                assert_eq!(io::ErrorKind::InvalidInput, error.kind(), "{what}");
                let size = MAX_MESSAGE_SIZE + 1;
                let reason = format!("{what} of {size} bytes exceeds the receiver's limit of {MAX_MESSAGE_SIZE} bytes");
                assert_eq!(reason, error.to_string());

                let payload = rmp_serde::to_vec(&too_large)?;
                let mut wire = BytesMut::new();
                wire.put_u32(u32::try_from(payload.len())?);
                wire.put_slice(&payload);
                let received = body_source(wire.freeze()).recv::<DirFrame>().await;
                let error = received.err().ok_or_else(|| format!("{what} is received"))?;
                assert_eq!(io::ErrorKind::InvalidData, error.kind(), "{what}");
            }
        }

        Ok(())
    }
}
