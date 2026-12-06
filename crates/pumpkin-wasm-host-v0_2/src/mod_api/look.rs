//! The optional `mod-server:look/provider` export: a module's lines for the
//! look panel. The host handles `melon:look` and asks it.

use pumpkin_core::net::java::play::look::Gathered;
use pumpkin_protocol::java::melon_look::{self as protocol, Target};
use pumpkin_wasm_host_common::{concurrent_store::LegacyStore, state::PluginHostState};
use wasmtime::AsContextMut;
use wasmtime::component::{Instance, InstancePre};

use super::bindings::exports::mod_server::look::provider::{self as wit, Guest, GuestIndices};
use super::bindings::mod_server::look::elements;

/// The export's instance name.
pub const EXPORT: &str = "mod-server:look/provider@0.2.0";

/// Where a module's look export sits, found before instantiation.
#[derive(Clone)]
pub struct LookIndices(GuestIndices);

impl LookIndices {
    /// None when the module has no look export; an error when it has one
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
    pub fn load(&self, store: impl AsContextMut, instance: &Instance) -> wasmtime::Result<Look> {
        self.0.load(store, instance).map(Look)
    }
}

/// A module's look export.
pub struct Look(Guest);

impl Look {
    /// Calls `gather` on the module's store.
    pub async fn gather(
        &self,
        store: &LegacyStore,
        player: uuid::Uuid,
        target: Target,
    ) -> wasmtime::Result<Option<Gathered>> {
        let func = self.0.func_gather();
        let request = wit::Request {
            player: player.to_string(),
            target: match target {
                Target::Block(pos) => wit::Target::Block(pos.into()),
                Target::Entity(id) => wit::Target::Entity(id),
            },
        };
        let answer = store
            .call_guest(move |mut guest| {
                Box::pin(async move { guest.call(func, (request,)).await.map(|(answer,)| answer) })
            })
            .await?;
        Ok(answer.map(gathered))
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
    }
}

fn item(stack: elements::Item) -> protocol::ItemRef {
    protocol::ItemRef {
        id: stack.id,
        count: stack.count,
    }
}
