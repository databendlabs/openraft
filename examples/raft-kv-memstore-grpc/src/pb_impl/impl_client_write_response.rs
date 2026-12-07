use openraft::AnyError;

use crate::pb;
use crate::typ::*;

/// Decodes a write response from the wire.
///
/// Protobuf lets a message omit any field, so a response without the `log_id` or `data` that
/// [`ClientWriteResponse`] requires is an error that names the missing field. If present,
/// `membership` must provide node metadata for each voter.
impl TryFrom<pb::ClientWriteResponse> for ClientWriteResponse {
    type Error = AnyError;

    fn try_from(r: pb::ClientWriteResponse) -> Result<Self, Self::Error> {
        let log_id = r.log_id.ok_or_else(|| AnyError::error("Missing `log_id` in ClientWriteResponse"))?;
        let data = r.data.ok_or_else(|| AnyError::error("Missing `data` in ClientWriteResponse"))?;

        Ok(ClientWriteResponse {
            log_id: log_id.into(),
            data,
            membership: r
                .membership
                .map(Membership::try_from)
                .transpose()
                .map_err(|e| AnyError::new(&e).add_context(|| "decoding membership in ClientWriteResponse"))?,
        })
    }
}

impl From<ClientWriteResponse> for pb::ClientWriteResponse {
    fn from(r: ClientWriteResponse) -> Self {
        pb::ClientWriteResponse {
            log_id: Some(r.log_id.into()),
            data: Some(r.data),
            membership: r.membership.map(|mem| mem.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use maplit::btreemap;
    use maplit::btreeset;
    use openraft::errors::NodeNotFound;
    use prost::Message;

    use crate::pb;
    use crate::typ::ClientWriteResponse;
    use crate::typ::LogId;
    use crate::typ::Membership;

    /// A response keeps its fields across the wire, with or without a membership.
    #[test]
    fn round_trip() -> Result<(), prost::DecodeError> {
        let node = |node_id| pb::Node {
            rpc_addr: format!("127.0.0.1:{}", 5050 + node_id),
            node_id,
        };
        let membership = Membership::new(
            vec![btreeset! {1, 2}, btreeset! {2, 3}],
            btreemap! {1 => node(1), 2 => node(2), 3 => node(3), 4 => node(4)},
        )
        .unwrap();

        for membership in [None, Some(membership)] {
            let log_id = LogId::new(3, 7);
            let data = pb::Response {
                value: Some("v".to_string()),
            };
            let response = ClientWriteResponse {
                log_id,
                data: data.clone(),
                membership: membership.clone(),
            };

            let bytes = pb::ClientWriteResponse::from(response).encode_to_vec();
            let decoded = pb::ClientWriteResponse::decode(bytes.as_slice())?;
            let actual = ClientWriteResponse::try_from(decoded).unwrap();

            assert_eq!(log_id, actual.log_id);
            assert_eq!(data, actual.data);
            assert_eq!(membership, actual.membership);
        }
        Ok(())
    }

    /// A response without a required field fails to decode with an error that names the field.
    #[test]
    fn missing_required_field() {
        let complete = || pb::ClientWriteResponse {
            log_id: Some(LogId::new(3, 7).into()),
            data: Some(pb::Response { value: None }),
            membership: None,
        };

        let no_log_id = pb::ClientWriteResponse {
            log_id: None,
            ..complete()
        };
        let err = ClientWriteResponse::try_from(no_log_id).unwrap_err();
        assert_eq!("Missing `log_id` in ClientWriteResponse", err.to_string());

        let no_data = pb::ClientWriteResponse {
            data: None,
            ..complete()
        };
        let err = ClientWriteResponse::try_from(no_data).unwrap_err();
        assert_eq!("Missing `data` in ClientWriteResponse", err.to_string());
    }

    #[test]
    fn response_preserves_membership_error() {
        let response = pb::ClientWriteResponse {
            log_id: Some(LogId::new(3, 7).into()),
            data: Some(pb::Response { value: None }),
            membership: Some(pb::Membership {
                configs: vec![pb::NodeIdSet {
                    node_ids: btreemap! {2 => ()},
                }],
                nodes: btreemap! {},
            }),
        };

        let err = ClientWriteResponse::try_from(response).unwrap_err();
        assert_eq!(Some(std::any::type_name::<NodeNotFound<u64>>()), err.get_type());
        assert!(err.to_string().contains("Node 2 not found"), "{err}");
    }
}
