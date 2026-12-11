//! The wire format of a streamed AppendEntries session between WAL nodes.
//!
//! The leader opens a session with a POST to [`PATH`] that asks to upgrade the connection to
//! [`PROTOCOL`]. After the follower's `101 Switching Protocols`, the connection carries frames both
//! ways, each a 4-byte big-endian length and that many bytes of JSON: the leader sends one
//! `AppendEntriesRequest` per frame, and the follower answers each, in order, with one
//! `Result<AppendReply, RaftError>`, the body of the unary `/append` route's response. The
//! follower passes the requests to `Raft::stream_append()`, so several are in flight at once.
//!
//! The leader shuts down its write half when its requests end; the follower then answers the
//! requests it has read and closes the connection.

use tokio_util::codec::LengthDelimitedCodec;

/// The route that opens a session.
pub(crate) const PATH: &str = "/append-stream";

/// The protocol of the `Upgrade` header.
pub(crate) const PROTOCOL: &str = "openraft-append";

/// The most requests the leader sends before their answers, as `Raft::stream_append()` buffers
/// on the follower, and the node's default for `--append-max-in-flight`.
pub(crate) const MAX_IN_FLIGHT: usize = 64;

/// The largest frame, 16 MiB, the body limit of the unary `/append` route.
const MAX_FRAME: usize = 16 * 1024 * 1024;

/// The codec of the frames, both ways.
pub(crate) fn codec() -> LengthDelimitedCodec {
    LengthDelimitedCodec::builder().max_frame_length(MAX_FRAME).new_codec()
}
