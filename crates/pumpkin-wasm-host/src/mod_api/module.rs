//! A server module of a zip mod: its exports and the store they run on.
//!
//! A Wasm component runs on its store's executor. A native library without the plugin API runs on
//! a store of its own, one call at a time on a blocking thread: its imports cost nanoseconds. One
//! with the plugin API runs on the concurrent bridge, as Pumpkin runs native plugins.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::mods::channels::look::Gathered;
use crate::{concurrent_store::LegacySyncReentry, plugin::WasmPlugin, state::PluginHostState};
use pumpkin_mod::proto::look::Target;
use wasmtime::component::InstancePre;
use wasmtime::{AsContextMut, Store, StoreContextMut};

use super::bindings::{channel_handler, look_provider, module};
use super::channels::{self, HandlerIndices};
use super::look::{self, LookIndices};
use crate::bindings::PluginIndices;

/// The world every server module exports, as a native library names it.
pub const MODULE_WORLD: &str = "mod-server:module@0.3.0/module";
/// The optional look world, as a native library names it.
pub const LOOK_WORLD: &str = "mod-server:module@0.3.0/look-provider";
/// The optional channel handler world, as a native library names it.
pub const CHANNEL_WORLD: &str = "mod-server:module@0.3.0/channel-handler";
/// The plugin world a module that uses the plugin API exports too.
pub const PLUGIN_WORLD: &str = "pumpkin:plugin@0.2.0/plugin";

/// How often the mod engine's epoch advances. A Wasm module running past its deadline traps,
/// and the host turns it off; native modules cannot be interrupted.
pub const EPOCH: Duration = Duration::from_millis(100);
/// Epochs that loading, `init` and `shutdown` may run: 10 s, as on the client.
pub const LONG_DEADLINE: u64 = 100;
/// Epochs that `tick`, `gather` and `receive` may run: 2 s, as on the client. Each `tick` renews it, so
/// it also bounds a plugin event handler of the module.
pub const DEADLINE: u64 = 20;

type Lifecycle = module::exports::mod_server::module::lifecycle::Guest;
type LifecycleIndices = module::exports::mod_server::module::lifecycle::GuestIndices;
type Look = look_provider::exports::mod_server::look::provider::Guest;
type Handler = channel_handler::exports::mod_server::channels::handler::Guest;

/// A component checked against the mod worlds, before instantiation.
pub struct PreparedComponent {
    instance_pre: InstancePre<PluginHostState>,
    lifecycle: LifecycleIndices,
    look: Option<LookIndices>,
    channels: Option<HandlerIndices>,
    plugin: Option<PluginIndices>,
}

/// Finds the component's exports: `lifecycle` (required), `look/provider`, `channels/handler`
/// and, with `plugin`, the plugin world.
pub fn prepare_component(
    instance_pre: &InstancePre<PluginHostState>,
    plugin: bool,
) -> wasmtime::Result<PreparedComponent> {
    Ok(PreparedComponent {
        lifecycle: LifecycleIndices::new(instance_pre)?,
        look: LookIndices::find(instance_pre)?,
        channels: HandlerIndices::find(instance_pre)?,
        plugin: plugin
            .then(|| PluginIndices::new(instance_pre))
            .transpose()?,
        instance_pre: instance_pre.clone(),
    })
}

/// A component's exports, on the store it was instantiated in.
pub struct ComponentExports {
    pub lifecycle: Lifecycle,
    pub look: Option<Look>,
    pub channels: Option<Handler>,
    /// The plugin world's exports, for a module that uses the plugin API.
    pub plugin: Option<crate::bindings::Plugin>,
}

/// Instantiates the component in `store`.
pub async fn instantiate_component(
    prepared: PreparedComponent,
    store: &mut Store<PluginHostState>,
    legacy_sync_reentry: &LegacySyncReentry,
) -> wasmtime::Result<ComponentExports> {
    let instance = legacy_sync_reentry
        .scope_bootstrap(prepared.instance_pre.instantiate_async(&mut *store))
        .await?;
    Ok(ComponentExports {
        lifecycle: prepared.lifecycle.load(&mut *store, &instance)?,
        look: prepared
            .look
            .map(|look| look.load(&mut *store, &instance))
            .transpose()?,
        channels: prepared
            .channels
            .map(|channels| channels.load(&mut *store, &instance))
            .transpose()?,
        plugin: prepared
            .plugin
            .map(|plugin| plugin.load(&mut *store, &instance))
            .transpose()?,
    })
}

/// A native module's worlds.
pub struct NativeExports<L, P, C> {
    pub lifecycle: Arc<L>,
    pub look: Option<Arc<P>>,
    pub channels: Option<Arc<C>>,
}

/// For a native module called on its own store.
pub type SequentialExports = NativeExports<
    module::native::Module,
    look_provider::native::LookProvider,
    channel_handler::native::ChannelHandler,
>;
/// For a native module on the concurrent bridge.
pub type ConcurrentExports = NativeExports<
    module::native_concurrent::Module,
    look_provider::native_concurrent::LookProvider,
    channel_handler::native_concurrent::ChannelHandler,
>;

/// Loads `module` from the native library at `path`, and `look-provider` and `channel-handler`
/// when it exports them.
///
/// # Safety
///
/// Runs the library's code: it must be a mod's module the server operator chose to run.
pub unsafe fn load_native_sequential(
    path: &std::path::Path,
) -> wasmtime::Result<SequentialExports> {
    // SAFETY: the caller vouches for the library.
    let lifecycle = unsafe { module::native::Module::new(path) }?;
    let look = if pumpkin_mod_native::exports_native_wit_world(path, LOOK_WORLD) {
        // SAFETY: as above.
        Some(Arc::new(unsafe {
            look_provider::native::LookProvider::new(path)
        }?))
    } else {
        None
    };
    let channels = if pumpkin_mod_native::exports_native_wit_world(path, CHANNEL_WORLD) {
        // SAFETY: as above.
        Some(Arc::new(unsafe {
            channel_handler::native::ChannelHandler::new(path)
        }?))
    } else {
        None
    };
    Ok(NativeExports {
        lifecycle: Arc::new(lifecycle),
        look,
        channels,
    })
}

/// Like [`load_native_sequential`], for the concurrent bridge.
///
/// # Safety
///
/// As [`load_native_sequential`].
pub unsafe fn load_native_concurrent(
    path: &std::path::Path,
) -> wasmtime::Result<ConcurrentExports> {
    // SAFETY: the caller vouches for the library.
    let lifecycle = unsafe { module::native_concurrent::Module::new(path) }?;
    let look = if pumpkin_mod_native::exports_native_wit_world(path, LOOK_WORLD) {
        // SAFETY: as above.
        Some(Arc::new(unsafe {
            look_provider::native_concurrent::LookProvider::new(path)
        }?))
    } else {
        None
    };
    let channels = if pumpkin_mod_native::exports_native_wit_world(path, CHANNEL_WORLD) {
        // SAFETY: as above.
        Some(Arc::new(unsafe {
            channel_handler::native_concurrent::ChannelHandler::new(path)
        }?))
    } else {
        None
    };
    Ok(NativeExports {
        lifecycle: Arc::new(lifecycle),
        look,
        channels,
    })
}

impl ConcurrentExports {
    /// Attaches every world to the store's concurrent runner.
    pub fn attach_concurrent_store(
        &self,
        runner: &Arc<dyn pumpkin_native_wit::ConcurrentStoreRunner<PluginHostState>>,
    ) {
        self.lifecycle.attach_concurrent_store(Arc::clone(runner));
        if let Some(look) = &self.look {
            look.attach_concurrent_store(Arc::clone(runner));
        }
        if let Some(channels) = &self.channels {
            channels.attach_concurrent_store(Arc::clone(runner));
        }
    }
}

/// Sets the store's epoch deadline `epochs` ahead of now, before a call into it.
async fn arm(plugin: &WasmPlugin, epochs: u64) -> wasmtime::Result<()> {
    plugin
        .store
        .handle()
        .run_with_accessor(move |accessor| {
            accessor.with(|mut access| access.as_context_mut().set_epoch_deadline(epochs));
            Box::pin(async { Ok(()) })
        })
        .await
}

/// A loaded server module.
pub enum ServerModule {
    /// A component, on its store's executor.
    Wasm {
        plugin: Arc<WasmPlugin>,
        lifecycle: Lifecycle,
        look: Option<Look>,
        channels: Option<Handler>,
    },
    /// A native library on its own store.
    Native {
        store: Arc<Mutex<Store<PluginHostState>>>,
        exports: SequentialExports,
    },
    /// A native library using the plugin API, on the concurrent bridge.
    NativeConcurrent {
        plugin: Arc<WasmPlugin>,
        exports: ConcurrentExports,
    },
}

impl ServerModule {
    /// The executor-backed plugin wrapper, for a module that has one.
    #[must_use]
    pub const fn wasm_plugin(&self) -> Option<&Arc<WasmPlugin>> {
        match self {
            Self::Wasm { plugin, .. } | Self::NativeConcurrent { plugin, .. } => Some(plugin),
            Self::Native { .. } => None,
        }
    }

    /// Whether the module exports `look/provider`.
    #[must_use]
    pub const fn has_look(&self) -> bool {
        match self {
            Self::Wasm { look, .. } => look.is_some(),
            Self::Native { exports, .. } => exports.look.is_some(),
            Self::NativeConcurrent { exports, .. } => exports.look.is_some(),
        }
    }

    /// Whether the module exports `channels/handler`.
    #[must_use]
    pub const fn has_channel_handler(&self) -> bool {
        match self {
            Self::Wasm { channels, .. } => channels.is_some(),
            Self::Native { exports, .. } => exports.channels.is_some(),
            Self::NativeConcurrent { exports, .. } => exports.channels.is_some(),
        }
    }

    /// Calls `init`.
    pub async fn init(&self) -> wasmtime::Result<Result<(), String>> {
        match self {
            Self::Wasm {
                plugin, lifecycle, ..
            } => {
                arm(plugin, LONG_DEADLINE).await?;
                let func = lifecycle.func_init();
                plugin
                    .store
                    .call_guest(move |mut guest| {
                        Box::pin(async move { guest.call(func, ()).await.map(|(result,)| result) })
                    })
                    .await
            }
            Self::Native { store, exports } => {
                let lifecycle = Arc::clone(&exports.lifecycle);
                on_own_store(store, move |store| lifecycle.call_init(store)).await
            }
            Self::NativeConcurrent { plugin, exports } => {
                let lifecycle = Arc::clone(&exports.lifecycle);
                bridged(plugin, move || lifecycle.call_init()).await
            }
        }
    }

    /// Calls `tick`.
    pub async fn tick(&self, tick: u64) -> wasmtime::Result<()> {
        match self {
            Self::Wasm {
                plugin, lifecycle, ..
            } => {
                arm(plugin, DEADLINE).await?;
                let func = lifecycle.func_tick();
                plugin
                    .store
                    .call_guest(move |mut guest| {
                        Box::pin(async move { guest.call(func, (tick,)).await })
                    })
                    .await
            }
            Self::Native { store, exports } => {
                let lifecycle = Arc::clone(&exports.lifecycle);
                on_own_store(store, move |store| lifecycle.call_tick(store, tick)).await
            }
            Self::NativeConcurrent { plugin, exports } => {
                let lifecycle = Arc::clone(&exports.lifecycle);
                bridged(plugin, move || lifecycle.call_tick(tick)).await
            }
        }
    }

    /// Calls `shutdown`. The store stays usable, so `on-unload` can follow.
    pub async fn shutdown(&self) -> wasmtime::Result<()> {
        match self {
            Self::Wasm {
                plugin, lifecycle, ..
            } => {
                arm(plugin, LONG_DEADLINE).await?;
                let func = lifecycle.func_shutdown();
                plugin
                    .store
                    .call_guest(move |mut guest| {
                        Box::pin(async move { guest.call(func, ()).await })
                    })
                    .await
            }
            Self::Native { store, exports } => {
                let lifecycle = Arc::clone(&exports.lifecycle);
                on_own_store(store, move |store| lifecycle.call_shutdown(store)).await
            }
            Self::NativeConcurrent { plugin, exports } => {
                let lifecycle = Arc::clone(&exports.lifecycle);
                bridged(plugin, move || lifecycle.call_shutdown()).await
            }
        }
    }

    /// Asks `look/provider` for `player`'s lines on `target`; none without the export.
    pub async fn gather(
        &self,
        player: uuid::Uuid,
        target: Target,
    ) -> wasmtime::Result<Option<Gathered>> {
        let request = look::request(player, target);
        let answer = match self {
            Self::Wasm {
                plugin,
                look: Some(look),
                ..
            } => {
                arm(plugin, DEADLINE).await?;
                let func = look.func_gather();
                plugin
                    .store
                    .call_guest(move |mut guest| {
                        Box::pin(async move {
                            guest.call(func, (request,)).await.map(|(answer,)| answer)
                        })
                    })
                    .await?
            }
            Self::Native {
                store,
                exports: NativeExports {
                    look: Some(look), ..
                },
            } => {
                let look = Arc::clone(look);
                on_own_store(store, move |store| look.call_gather(store, &request)).await?
            }
            Self::NativeConcurrent {
                plugin,
                exports: NativeExports {
                    look: Some(look), ..
                },
            } => {
                let look = Arc::clone(look);
                bridged(plugin, move || look.call_gather(&request)).await?
            }
            _ => None,
        };
        Ok(answer.map(look::gathered))
    }

    /// Gives `channels/handler` a packet from `player` on `channel`; nothing without the
    /// export.
    pub async fn receive(
        &self,
        player: uuid::Uuid,
        channel: String,
        packet: pumpkin_mod::channel::Packet,
    ) -> wasmtime::Result<()> {
        let player = player.to_string();
        let packet = channels::to_wit(packet);
        match self {
            Self::Wasm {
                plugin,
                channels: Some(handler),
                ..
            } => {
                arm(plugin, DEADLINE).await?;
                let func = handler.func_receive();
                plugin
                    .store
                    .call_guest(move |mut guest| {
                        Box::pin(async move { guest.call(func, (player, channel, packet)).await })
                    })
                    .await
            }
            Self::Native {
                store,
                exports:
                    NativeExports {
                        channels: Some(handler),
                        ..
                    },
            } => {
                let handler = Arc::clone(handler);
                on_own_store(store, move |store| {
                    handler.call_receive(store, &player, &channel, &packet)
                })
                .await
            }
            Self::NativeConcurrent {
                plugin,
                exports:
                    NativeExports {
                        channels: Some(handler),
                        ..
                    },
            } => {
                let handler = Arc::clone(handler);
                bridged(plugin, move || {
                    handler.call_receive(&player, &channel, &packet)
                })
                .await
            }
            _ => Ok(()),
        }
    }
}

/// Runs `call` on a native module's own store, on a blocking thread: the module's code may take
/// its time without holding up the async runtime.
async fn on_own_store<R: Send + 'static>(
    store: &Arc<Mutex<Store<PluginHostState>>>,
    call: impl FnOnce(StoreContextMut<'_, PluginHostState>) -> wasmtime::Result<R> + Send + 'static,
) -> wasmtime::Result<R> {
    let store = Arc::clone(store);
    tokio::task::spawn_blocking(move || {
        let mut store = store.lock().unwrap_or_else(PoisonError::into_inner);
        call(store.as_context_mut())
    })
    .await
    .map_err(|error| wasmtime::Error::msg(format!("native module call failed: {error}")))?
}

/// Runs a native export on the concurrent bridge of `plugin`'s store.
async fn bridged<R: Send + 'static>(
    plugin: &WasmPlugin,
    call: impl FnOnce() -> wasmtime::Result<R> + Send + 'static,
) -> wasmtime::Result<R> {
    plugin
        .store
        .call_guest(move |mut guest| {
            Box::pin(async move { guest.call_native_concurrent(call).await })
        })
        .await
}
