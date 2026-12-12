//! The wire format of a streamed AppendEntries session between WAL nodes.
//!
//! The leader opens a session with a POST to [`PATH`] that asks to upgrade the connection to
//! [`PROTOCOL`]. After the follower's `101 Switching Protocols`, the connection carries frames both
//! ways, each a 4-byte big-endian length and that many bytes of JSON: the leader sends one
//! `AppendEntriesRequest` per frame, and the follower answers each, in order, with one
//! `Result<AppendReply, RaftError>`, the body of the unary `/append` route's response. The
//! follower passes the requests to `Raft::stream_append()`, so several are in flight at once.
//!
//! A session that ends with every request answered and accepted leaves its connection open, and
//! the client's next session sends on it, so the follower's `Raft::stream_append()` takes the
//! sessions of one connection as one stream. Openraft sends each heartbeat as a session of its own,
//! so without this each heartbeat opened a connection. The follower closes the connection when its
//! `Raft::stream_append()` ends, at a rejected request or an error; the leader drops it when a
//! session fails or is dropped before it ends.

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
