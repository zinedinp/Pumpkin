//! `mod-server:channels`: the `channels` import and the optional `handler` export.
//!
//! With the import a module sends on its mod's channels; the export gets their packets. The host
//! decodes and encodes them ([`crate::mods::channels::defined`]).

use crate::state::PluginHostState;
use pumpkin_mod::channel as protocol;
use wasmtime::AsContextMut;
use wasmtime::component::{Instance, InstancePre};

use super::bindings::channel_handler::exports::mod_server::channels::handler::{
    Guest, GuestIndices,
};
use super::bindings::channel_handler::mod_server::channels::types as handler_types;
use super::mod_server::channels::channels::Host;
use super::mod_server::channels::types::{self, Negotiated, Packet};

/// The export's instance name.
pub const EXPORT: &str = "mod-server:channels/handler@0.3.0";

/// Where a component's channel handler export sits, found before instantiation.
#[derive(Clone)]
pub struct HandlerIndices(GuestIndices);

impl HandlerIndices {
    /// None when the component has no handler export; an error when it has one that does not
    /// match the WIT.
    pub fn find(instance_pre: &InstancePre<PluginHostState>) -> wasmtime::Result<Option<Self>> {
        if instance_pre
            .component()
            .get_export_index(None, EXPORT)
            .is_none()
        {
            return Ok(None);
        }
        GuestIndices::new(instance_pre).map(|indices| Some(Self(indices)))
    }

    /// The export of an instance of this component.
    pub fn load(&self, store: impl AsContextMut, instance: &Instance) -> wasmtime::Result<Guest> {
        self.0.load(store, instance)
    }
}

impl types::Host for PluginHostState {}

impl Host for PluginHostState {
    fn send(
        &mut self,
        player: String,
        channel: String,
        packet: Packet,
    ) -> wasmtime::Result<Result<(), String>> {
        let (Some(channels), Some(server), Some(owner)) =
            (&self.mod_channels, &self.server, &self.mod_id)
        else {
            return Ok(Err("only a mod's module has channels".to_owned()));
        };
        let Ok(uuid) = uuid::Uuid::parse_str(&player) else {
            return Ok(Err(format!("`{player}` is not a player uuid")));
        };
        Ok(channels
            .defined
            .send(server, uuid, owner, &channel, &from_wit(packet)))
    }

    fn active(&mut self, player: String, channel: String) -> wasmtime::Result<Option<Negotiated>> {
        let (Some(channels), Ok(uuid)) = (&self.mod_channels, uuid::Uuid::parse_str(&player))
        else {
            return Ok(None);
        };
        Ok(channels
            .defined
            .agreed(uuid, &channel)
            .map(|agreed| Negotiated {
                channel: agreed.name,
                version: agreed.client_version.to_string(),
                features: agreed.features,
            }))
    }

    fn players(&mut self, channel: String) -> wasmtime::Result<Vec<String>> {
        Ok(self
            .mod_channels
            .as_ref()
            .map_or_else(Vec::new, |channels| {
                channels
                    .defined
                    .players(&channel)
                    .iter()
                    .map(uuid::Uuid::to_string)
                    .collect()
            }))
    }
}

/// A packet a module sends, in the codec's terms.
fn from_wit(packet: Packet) -> protocol::Packet {
    let scalar = |scalar: types::Scalar| match scalar {
        types::Scalar::Boolean(b) => protocol::Scalar::Bool(b),
        types::Scalar::Signed(i) => protocol::Scalar::Signed(i),
        types::Scalar::Unsigned(u) => protocol::Scalar::Unsigned(u),
        types::Scalar::Float(f) => protocol::Scalar::Float(f),
        types::Scalar::Text(text) => protocol::Scalar::Text(text),
        types::Scalar::Bytes(bytes) => protocol::Scalar::Bytes(bytes),
        types::Scalar::Uuid(uuid) => protocol::Scalar::Uuid(uuid),
        types::Scalar::Pos((x, y, z)) => protocol::Scalar::Pos(x, y, z),
    };
    protocol::Packet {
        name: packet.name,
        fields: packet
            .fields
            .into_iter()
            .map(|field| protocol::Field {
                name: field.name,
                value: match field.value {
                    types::Value::One(one) => protocol::Value::One(scalar(one)),
                    types::Value::Many(many) => {
                        protocol::Value::Many(many.into_iter().map(scalar).collect())
                    }
                },
            })
            .collect(),
    }
}

/// A packet a module gets, in the handler's terms.
pub(crate) fn to_wit(packet: protocol::Packet) -> handler_types::Packet {
    let scalar = |scalar: protocol::Scalar| match scalar {
        protocol::Scalar::Bool(b) => handler_types::Scalar::Boolean(b),
        protocol::Scalar::Signed(i) => handler_types::Scalar::Signed(i),
        protocol::Scalar::Unsigned(u) => handler_types::Scalar::Unsigned(u),
        protocol::Scalar::Float(f) => handler_types::Scalar::Float(f),
        protocol::Scalar::Text(text) => handler_types::Scalar::Text(text),
        protocol::Scalar::Bytes(bytes) => handler_types::Scalar::Bytes(bytes),
        protocol::Scalar::Uuid(uuid) => handler_types::Scalar::Uuid(uuid),
        protocol::Scalar::Pos(x, y, z) => handler_types::Scalar::Pos((x, y, z)),
    };
    handler_types::Packet {
        name: packet.name,
        fields: packet
            .fields
            .into_iter()
            .map(|field| handler_types::Field {
                name: field.name,
                value: match field.value {
                    protocol::Value::One(one) => handler_types::Value::One(scalar(one)),
                    protocol::Value::Many(many) => {
                        handler_types::Value::Many(many.into_iter().map(scalar).collect())
                    }
                },
            })
            .collect(),
    }
}
