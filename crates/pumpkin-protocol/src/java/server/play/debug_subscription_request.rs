use crate::{
    ServerPacket, VarInt,
    ser::{NetworkReadExt, ReadingError},
};
use pumpkin_data::packet::serverbound::play::DEBUG_SUBSCRIPTION_REQUEST;
use pumpkin_macros::java_packet;
use pumpkin_util::version::JavaMinecraftVersion;

/// `ServerboundDebugSubscriptionRequestPacket`: the whole set of debug
/// subscriptions the client wants, as `debug_subscription` registry ids.
#[java_packet(DEBUG_SUBSCRIPTION_REQUEST)]
pub struct SDebugSubscriptionRequest {
    pub subscriptions: Vec<VarInt>,
}

impl SDebugSubscriptionRequest {
    /// `DebugSubscriptions.DEDICATED_SERVER_TICK_TIME`.
    pub const TICK_TIME: i32 = 0;
    /// The vanilla codec's set size limit.
    const MAX_SUBSCRIPTIONS: usize = 32;

    #[must_use]
    pub fn wants(&self, subscription: i32) -> bool {
        self.subscriptions.iter().any(|id| id.0 == subscription)
    }
}

impl<'a> ServerPacket<'a> for SDebugSubscriptionRequest {
    fn read(bytebuf: &mut &'a [u8], _version: &JavaMinecraftVersion) -> Result<Self, ReadingError> {
        let count = bytebuf.get_var_int()?.0;
        let count = usize::try_from(count)
            .ok()
            .filter(|&count| count <= Self::MAX_SUBSCRIPTIONS)
            .ok_or_else(|| ReadingError::TooLarge(format!("{count} debug subscriptions")))?;
        let subscriptions = (0..count)
            .map(|_| bytebuf.get_var_int())
            .collect::<Result<_, _>>()?;
        Ok(Self { subscriptions })
    }
}

impl crate::ClientPacket for SDebugSubscriptionRequest {
    fn write_packet_data(
        &self,
        mut write: impl std::io::Write,
        _version: &JavaMinecraftVersion,
    ) -> Result<(), crate::ser::WritingError> {
        use crate::ser::NetworkWriteExt;
        let count = i32::try_from(self.subscriptions.len()).map_err(|_| {
            crate::ser::WritingError::Message("too many debug subscriptions".into())
        })?;
        write.write_var_int(&VarInt(count))?;
        for id in &self.subscriptions {
            write.write_var_int(id)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ClientPacket;

    #[test]
    fn the_count_comes_before_the_ids() {
        let version = JavaMinecraftVersion::V_26_4;
        let read = |bytes: &[u8]| SDebugSubscriptionRequest::read(&mut &*bytes, &version);
        let tick = |bytes: &[u8]| {
            read(bytes)
                .unwrap()
                .wants(SDebugSubscriptionRequest::TICK_TIME)
        };
        assert!(tick(&[1, 0]));
        assert!(!tick(&[0]));
        assert!(!tick(&[1, 3]));
        assert!(read(&[33]).is_err());

        let packet = read(&[2, 3, 0]).unwrap();
        let mut bytes = Vec::new();
        packet.write_packet_data(&mut bytes, &version).unwrap();
        assert_eq!(bytes, [2, 3, 0]);
    }
}
