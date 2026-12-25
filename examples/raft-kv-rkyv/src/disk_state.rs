use std::collections::BTreeMap;
use std::io;

use bincode::Options;
use openraft::alias::VoteOf;
use serde::Deserialize;
use serde::Serialize;

use crate::Entry;
use crate::LogId;
use crate::TypeConfig;

/// One complete, versioned disk generation. Application data remains archived bytes.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct DiskState {
    pub(crate) entries: BTreeMap<u64, Entry>,
    pub(crate) vote: Option<VoteOf<TypeConfig>>,
    pub(crate) committed: Option<LogId>,
    pub(crate) purged: Option<LogId>,
}

impl DiskState {
    // Changing native metadata, the Command schema, rkyv settings, or encoding requires a
    // new disk version (and an explicit migration). This is independent of the wire codec.
    const MAGIC: &[u8; 8] = b"ORKYV001";
    /// The magic followed by the CRC32 of the body.
    const HEADER_LEN: usize = Self::MAGIC.len() + 4;
    pub(crate) const MAX_BYTES: u64 = 64 * 1024 * 1024;

    pub(crate) fn encode(&self) -> io::Result<Vec<u8>> {
        let body = bincode::DefaultOptions::new()
            .with_fixint_encoding()
            .with_limit(Self::MAX_BYTES - Self::HEADER_LEN as u64)
            .serialize(self)
            .map_err(io::Error::other)?;
        let mut bytes = Vec::with_capacity(Self::HEADER_LEN + body.len());
        bytes.extend_from_slice(Self::MAGIC);
        bytes.extend_from_slice(&crc32fast::hash(&body).to_le_bytes());
        bytes.extend_from_slice(&body);
        Ok(bytes)
    }

    pub(crate) fn decode(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() < Self::HEADER_LEN || bytes.len() as u64 > Self::MAX_BYTES || !bytes.starts_with(Self::MAGIC) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported or truncated disk image",
            ));
        }
        let (header, body) = bytes.split_at(Self::HEADER_LEN);
        if header[Self::MAGIC.len()..] != crc32fast::hash(body).to_le_bytes() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "disk image checksum mismatch",
            ));
        }
        let state: Self = bincode::DefaultOptions::new()
            .with_fixint_encoding()
            .with_limit(Self::MAX_BYTES - Self::HEADER_LEN as u64)
            .reject_trailing_bytes()
            .deserialize(body)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        // ArchiveBuffer's serde decoder validates each archive in its final aligned allocation.
        if state.entries.iter().any(|(index, entry)| *index != entry.log_id.index) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "entry index mismatch"));
        }
        // Readers return the decoded map range as is, so the entries must fill exactly the
        // interval `(purged, last]` that `get_log_state` reports: no entry at or below the purge
        // marker, and no hole. `next` is `None` once an index reaches `u64::MAX`, after which no
        // entry may follow.
        let mut next = state.purged.map_or(Some(0), |purged| purged.index.checked_add(1));
        for &index in state.entries.keys() {
            if next != Some(index) {
                let expected = next.map_or_else(|| "none".to_string(), |next| next.to_string());
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("retained log is not contiguous: found entry {index}, expected {expected}"),
                ));
            }
            next = index.checked_add(1);
        }
        Ok(state)
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use openraft::vote::RaftLeaderId;

    use super::DiskState;
    use crate::CommittedLeaderId;
    use crate::Entry;
    use crate::LogId;
    use crate::Payload;

    fn id(index: u64) -> LogId {
        LogId::new(CommittedLeaderId::new(1, 1), index)
    }

    /// Encode a canonical image with the purge marker at `purged` and an entry at each index.
    fn image(purged: Option<u64>, indexes: &[u64]) -> io::Result<Vec<u8>> {
        let mut state = DiskState {
            purged: purged.map(id),
            ..DiskState::default()
        };
        for &index in indexes {
            state.entries.insert(index, Entry {
                log_id: id(index),
                timestamp: Default::default(),
                payload: Payload::Blank,
            });
        }
        state.encode()
    }

    #[test]
    fn decode_accepts_contiguous_retained_logs() -> anyhow::Result<()> {
        for (case, purged, indexes) in [
            ("empty log", None, vec![]),
            ("unpurged log", None, vec![0, 1, 2]),
            ("entries after the purge marker", Some(4), vec![5, 6, 7]),
            ("fully purged log", Some(9), vec![]),
            ("entries up to u64::MAX", Some(u64::MAX - 2), vec![
                u64::MAX - 1,
                u64::MAX,
            ]),
            ("purge marker at u64::MAX", Some(u64::MAX), vec![]),
        ] {
            let state = DiskState::decode(&image(purged, &indexes)?)?;
            assert_eq!(purged.map(id), state.purged, "{case}");
            assert_eq!(indexes, state.entries.keys().copied().collect::<Vec<_>>(), "{case}");
        }
        Ok(())
    }

    #[test]
    fn decode_rejects_an_inconsistent_retained_interval() -> anyhow::Result<()> {
        for (case, purged, indexes) in [
            ("hole before the first unpurged entry", None, vec![1, 2]),
            ("hole between entries", None, vec![0, 2]),
            ("entry at the purge marker", Some(4), vec![4, 5]),
            ("entries below the purge marker", Some(4), vec![2, 3, 4, 5]),
            ("hole after the purge marker", Some(4), vec![6, 7]),
            ("entry at a purge marker of u64::MAX", Some(u64::MAX), vec![u64::MAX]),
        ] {
            let error = DiskState::decode(&image(purged, &indexes)?).err().expect(case);
            assert_eq!(io::ErrorKind::InvalidData, error.kind(), "{case}");
        }
        Ok(())
    }
}
