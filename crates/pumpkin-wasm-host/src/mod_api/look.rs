//! The optional `mod-server:look/provider` export: a module's lines for the
//! look panel. The host handles `melon:look` and asks it.

use crate::mods::channels::look::Gathered;
use crate::state::PluginHostState;
use pumpkin_mod::proto::look::{self as protocol, Target};
use wasmtime::AsContextMut;
use wasmtime::component::{Instance, InstancePre};

use super::bindings::look_provider::exports::mod_server::look::provider::{
    self as wit, Guest, GuestIndices,
};
use super::bindings::look_provider::mod_server::look::elements;

/// The export's instance name.
pub const EXPORT: &str = "mod-server:look/provider@0.3.0";

/// Where a component's look export sits, found before instantiation.
#[derive(Clone)]
pub struct LookIndices(GuestIndices);

impl LookIndices {
    /// None when the component has no look export; an error when it has one
    /// that does not match the WIT.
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

/// The request for `player` looking at `target`.
pub(crate) fn request(player: uuid::Uuid, target: Target) -> wit::Request {
    wit::Request {
        player: player.to_string(),
        target: match target {
            Target::Block(pos) => wit::Target::Block(pos.into()),
            Target::Entity(id) => wit::Target::Entity(id),
        },
    }
}

/// An answer in the protocol's terms.
pub(crate) fn gathered(answer: wit::Answer) -> Gathered {
    Gathered {
        order: answer.order,
        lines: answer
            .lines
            .into_iter()
            .map(|line| line.into_iter().map(element).collect())
            .collect(),
    }
}

fn element(element: elements::Element) -> protocol::Element {
    match element {
        elements::Element::Text(text) => protocol::Element::Text(text),
        elements::Element::Item(stack) => protocol::Element::Item(item(stack)),
        elements::Element::Items(grid) => protocol::Element::Items {
            items: grid.items.into_iter().map(item).collect(),
            columns: grid.columns,
        },
        elements::Element::Progress(bar) => protocol::Element::Progress {
            value: bar.value,
            text: bar.text,
            color: bar.color,
        },
        elements::Element::Hearts(hearts) => protocol::Element::Hearts {
            value: hearts.value,
            max: hearts.max,
        },
        elements::Element::Space(width) => protocol::Element::Space(width),
        elements::Element::Icon(sprite) => protocol::Element::Icon(sprite),
    }
}

fn item(stack: elements::Item) -> protocol::ItemRef {
    protocol::ItemRef {
        id: stack.id,
        count: stack.count,
    }
}
