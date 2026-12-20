//! The mod host: runs the server modules of zip mods beside the plugin manager, not in it.
//!
//! A module is a Wasm component or a native library exporting `mod-server:module/module`. It
//! gets `init` once, `tick` every game tick and `shutdown` at the end. One that also exports the
//! plugin world gets the plugin API: `on-load` with a context before `init`, `on-unload` after
//! `shutdown`, and whatever it registered goes when it stops. The mod's manifest permissions
//! apply to it, not its plugin metadata's. One that exports `mod-server:channels/handler` gets
//! the packets of its mod's channels, in order, one `receive` at a time.

use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use crate::mod_api::module::{
    self as mod_module, ServerModule, instantiate_component, prepare_component,
};
use crate::{
    concurrent_store::{self, LegacyStore, LegacySyncReentry, TokioSpawner},
    plugin::{WasmPlugin, scan_component_names},
    scheduler::TaskScheduler,
    state::PluginHostState,
};
use pumpkin_core::plugin::mods::{LoginQuery, ModHost};
use pumpkin_core::plugin::{BoxFuture, Context, PluginFuture, PluginMetadata};
use pumpkin_core::server::Server;
use pumpkin_mod::proto::mods::{self as mods_proto, Hello};
use pumpkin_mod::{ModError, ModsConfig, ModuleKind, PreparedMod, PreparedModule};
use tokio::sync::mpsc;
use tracing::{error, info, warn};
use wasmtime::component::Linker;
use wasmtime::{Engine, Store};

use crate::runtime::{self, Sandbox, StoreHandleConcurrentRunner};
use channels::Channels;
use channels::defined::{Incoming, Receiver};
use channels::look::{Gathered, LookProvider, Target};

pub mod channels;
#[cfg(test)]
mod tests;

/// Runs the zip mods' server modules; see the [module docs](self).
pub struct WasmModHost {
    config: ModsConfig,
    /// How `prepare` went: it registers once, however often it is called.
    prepare_result: OnceLock<Result<(), String>>,
    /// What `prepare` made, until `start` runs it.
    prepared: Mutex<Vec<PreparedMod>>,
    /// The mods and ids a joining client must share, from `prepare`.
    hello: Mutex<Hello>,
    /// Melon's plugin channels, with the modules' look providers, and the mods' channels.
    channels: Arc<Channels>,
    legacy_sync_reentry: LegacySyncReentry,
    task_scheduler: Arc<TaskScheduler>,
    modules: Mutex<Vec<Arc<Running>>>,
    /// Ticks since start, what `tick` gets.
    ticks: AtomicU64,
}

/// A started module.
struct Running {
    /// `<mod id>/<module>`, for the log.
    label: String,
    module: ServerModule,
    /// The plugin context, for a module that uses the plugin API.
    context: Option<Arc<Context>>,
    look: Mutex<Option<Arc<dyn LookProvider>>>,
    /// The queue of its `channels/handler`, while it gets packets.
    receiver: Mutex<Option<Arc<Receiver>>>,
    /// A `tick` call is still running.
    busy: AtomicBool,
    /// Failed or stopping: no more calls.
    off: AtomicBool,
}

/// What loading modules needs, made once per start.
struct Setup {
    engine: Engine,
    native_engine: Engine,
    cache_dir: PathBuf,
    /// `config/` in the game folder: a module's data folder is `config/<mod id>/`, beside its
    /// values in `config/<mod id>.toml`, as on the client.
    data_dir: PathBuf,
    linker: Linker<PluginHostState>,
    plugin_linker: Linker<PluginHostState>,
}

impl WasmModHost {
    /// A host for the mods `config` names, sharing `legacy_sync_reentry` with the plugin loaders,
    /// so calls between mods and plugins are seen as one chain.
    #[must_use]
    pub fn new(legacy_sync_reentry: LegacySyncReentry, config: ModsConfig) -> Self {
        Self {
            config,
            prepare_result: OnceLock::new(),
            prepared: Mutex::new(Vec::new()),
            hello: Mutex::default(),
            channels: Arc::default(),
            legacy_sync_reentry,
            task_scheduler: Arc::new(TaskScheduler::new()),
            modules: Mutex::new(Vec::new()),
            ticks: AtomicU64::new(0),
        }
    }

    fn running(&self) -> Vec<Arc<Running>> {
        self.modules
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    async fn start_all(&self, server: &Arc<Server>, mods: &[PreparedMod]) {
        if mods.iter().all(|m| m.modules.is_empty()) {
            return;
        }
        let setup = match Setup::new(&self.config.dir) {
            Ok(setup) => setup,
            Err(error) => {
                error!("Zip mods: the mod host did not start: {error:#}");
                return;
            }
        };
        for prepared in mods {
            for module in &prepared.modules {
                let label = format!("{}/{}", module.mod_id, module.name);
                match self
                    .start_module(server, &setup, prepared, module, &label)
                    .await
                {
                    Ok(running) => self
                        .modules
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(running),
                    Err(error) => error!("Zip mod module {label} did not start: {error:#}"),
                }
            }
        }
        let started = self.running().len();
        if started > 0 {
            info!("Zip mods: {started} server module(s) running");
        }
    }

    /// Loads one module, runs its plugin `on-load` if it has the plugin API, then `init`.
    async fn start_module(
        &self,
        server: &Arc<Server>,
        setup: &Setup,
        prepared: &PreparedMod,
        module: &PreparedModule,
        label: &str,
    ) -> wasmtime::Result<Arc<Running>> {
        let id = &module.mod_id;
        let plugin_name = if module.name == *id {
            id.clone()
        } else {
            format!("{id}.{}", module.name)
        };
        let permissions: Vec<String> = prepared
            .manifest
            .info
            .permissions
            .iter()
            .map(|permission| permission.as_str().to_owned())
            .collect();
        let data_dir = setup.data_dir.join(id);
        let sandbox = Sandbox::new(
            server,
            &plugin_name,
            &permissions,
            || data_dir,
            module.kind == ModuleKind::Native,
        )?;
        let mut state = PluginHostState::new();
        sandbox.apply(&mut state);
        state.mod_id = Some(id.clone());
        state.mod_channels = Some(Arc::clone(&self.channels));
        state.name = Some(plugin_name.clone());
        state.server = Some(Arc::clone(server));

        let (module, metadata) = match module.kind {
            ModuleKind::Wasm => self.load_wasm(setup, &module.path, state).await?,
            ModuleKind::Native => {
                match pumpkin_native_wit::detect_native_wit_world_version(&module.path) {
                    Some(version) => {
                        self.load_native_plugin(&module.path, state, version)
                            .await?
                    }
                    None => (load_native(setup, &module.path, state)?, None),
                }
            }
        };

        let context = if let Some(metadata) = metadata {
            let Some(plugin) = module.wasm_plugin() else {
                return Err(wasmtime::Error::msg(
                    "a module with the plugin API needs an executor",
                ));
            };
            let context = Arc::new(Context::new(
                PluginMetadata {
                    name: plugin_name,
                    permissions,
                    ..metadata
                },
                Arc::clone(server),
                Arc::clone(&server.plugin_manager),
                Arc::clone(&pumpkin_core::LOGGER_IMPL),
            ));
            let loaded =
                runtime::call_on_load(plugin, Arc::clone(&context), None::<fn(&mut _)>).await;
            if let Err(error) = loaded.map_err(|error| format!("{error:#}")).flatten() {
                server.plugin_manager.release_context(&context).await;
                return Err(wasmtime::Error::msg(format!("on-load failed: {error}")));
            }
            Some(context)
        } else {
            None
        };

        let running = Arc::new(Running {
            label: label.to_owned(),
            module,
            context,
            look: Mutex::new(None),
            receiver: Mutex::new(None),
            busy: AtomicBool::new(false),
            off: AtomicBool::new(false),
        });
        let init = running
            .module
            .init()
            .await
            .map_err(|error| format!("{error:#}"))
            .flatten();
        if let Err(error) = init {
            stop_module(server, &self.channels, &running, false).await;
            return Err(wasmtime::Error::msg(format!("init failed: {error}")));
        }
        self.attach(server, &running, id);
        Ok(running)
    }

    /// Hands the started module of mod `id` what it exports beside the lifecycle: look lines
    /// and its channels' packets.
    fn attach(&self, server: &Server, running: &Arc<Running>, id: &str) {
        if running.module.has_look() {
            let provider: Arc<dyn LookProvider> = Arc::new(ModLook {
                module: Arc::downgrade(running),
                source: id.to_owned(),
                warned: AtomicBool::new(false),
            });
            *running.look.lock().unwrap_or_else(PoisonError::into_inner) = Some(provider.clone());
            self.channels.look.register(server, provider);
        }
        if running.module.has_channel_handler() {
            let (receiver, packets) = Receiver::new(id.to_owned());
            spawn_receiver(server, Arc::downgrade(running), packets);
            *running
                .receiver
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&receiver));
            self.channels.defined.register(receiver);
        }
    }

    /// A component; with the plugin API when it exports `pumpkin:plugin/metadata`.
    async fn load_wasm(
        &self,
        setup: &Setup,
        path: &Path,
        state: PluginHostState,
    ) -> wasmtime::Result<(ServerModule, Option<PluginMetadata>)> {
        let bytes = std::fs::read(path)?;
        let plugin_version = scan_component_names(&bytes)?.metadata_version;
        if let Some(version) = &plugin_version {
            check_plugin_version(version)?;
        }
        let uses_plugin = plugin_version.is_some();
        let component = runtime::load_component(&setup.engine, &bytes, &setup.cache_dir)?;
        let linker = if uses_plugin {
            &setup.plugin_linker
        } else {
            &setup.linker
        };
        let prepared = prepare_component(&linker.instantiate_pre(&component)?, uses_plugin)?;

        let mut store = Store::new(&setup.engine, state);
        store.limiter(|state| &mut state.limits);
        store.set_epoch_deadline(mod_module::LONG_DEADLINE);
        let exports =
            instantiate_component(prepared, &mut store, &self.legacy_sync_reentry).await?;
        let metadata = match &exports.plugin {
            Some(plugin) => {
                // The manifest's permissions hold, not those the metadata asks for.
                let permissions = store.data().permissions.clone();
                let metadata =
                    crate::describe_plugin(&mut store, plugin, &self.legacy_sync_reentry).await?;
                store.data_mut().permissions = permissions;
                Some(metadata)
            }
            None => None,
        };
        let plugin_instance: Arc<dyn Any + Send + Sync> = match exports.plugin {
            Some(plugin) => Arc::new(crate::Plugin::Wasm(Box::new(plugin))),
            None => Arc::new(()),
        };
        let store = self.start_store(store).await?;
        let plugin = self
            .wrap(
                store,
                plugin_instance,
                plugin_version.unwrap_or_default(),
                "wasm",
            )
            .await?;
        Ok((
            ServerModule::Wasm {
                plugin,
                lifecycle: exports.lifecycle,
                look: exports.look,
                channels: exports.channels,
            },
            metadata,
        ))
    }

    /// A native library that exports the plugin world too: on the concurrent bridge.
    async fn load_native_plugin(
        &self,
        path: &Path,
        state: PluginHostState,
        version: String,
    ) -> wasmtime::Result<(ServerModule, Option<PluginMetadata>)> {
        check_plugin_version(&version)?;
        let engine = runtime::NATIVE_CONCURRENT_ENGINE
            .as_ref()
            .map_err(|error| wasmtime::Error::msg(error.clone()))?;
        let (plugin, mut store) = crate::load_native_plugin(engine, path)?;
        *store.data_mut() = state;
        // SAFETY: a module of a mod the server operator enabled, like a native plugin in
        // `plugins/`.
        let exports = unsafe { mod_module::load_native_concurrent(path) }?;
        let store = self.start_store(store).await?;
        let runner: Arc<dyn pumpkin_native_wit::ConcurrentStoreRunner<PluginHostState>> =
            Arc::new(StoreHandleConcurrentRunner(store.handle()));
        plugin.attach_concurrent_store(Arc::clone(&runner));
        exports.attach_concurrent_store(&runner);

        let plugin = Arc::new(plugin);
        let wasm_plugin = self
            .wrap(
                store,
                Arc::clone(&plugin) as Arc<dyn Any + Send + Sync>,
                version,
                "native-wit",
            )
            .await?;
        let init = Arc::clone(&plugin);
        wasm_plugin
            .store
            .call_guest(move |mut guest| {
                Box::pin(async move { init.call_init_plugin(&mut guest).await })
            })
            .await?;
        let describe = Arc::clone(&plugin);
        let metadata = wasm_plugin
            .store
            .call_guest(move |mut guest| {
                Box::pin(async move { describe.call_get_metadata(&mut guest).await })
            })
            .await?;
        Ok((
            ServerModule::NativeConcurrent {
                plugin: wasm_plugin,
                exports,
            },
            Some(metadata),
        ))
    }

    async fn start_store(&self, store: Store<PluginHostState>) -> wasmtime::Result<LegacyStore> {
        concurrent_store::start_legacy_store(
            store,
            self.legacy_sync_reentry.clone(),
            Arc::new(TokioSpawner::new(tokio::runtime::Handle::current())),
        )
        .await
    }

    /// The plugin wrapper the plugin host functions find through the store data.
    /// `api_version` is empty for a module without the plugin API.
    async fn wrap(
        &self,
        store: LegacyStore,
        plugin_instance: Arc<dyn Any + Send + Sync>,
        api_version: String,
        language: &str,
    ) -> wasmtime::Result<Arc<WasmPlugin>> {
        let plugin = Arc::new(WasmPlugin {
            plugin_instance,
            api_version,
            binding_language: Some(language.to_owned()),
            store,
            task_scheduler: Arc::clone(&self.task_scheduler),
        });
        let weak = Arc::downgrade(&plugin);
        plugin
            .store
            .call(move |state| state.plugin = Some(weak))
            .await?;
        Ok(plugin)
    }
}

/// A mod's module can use the plugin API in version 0.2 only.
fn check_plugin_version(version: &str) -> wasmtime::Result<()> {
    if version.starts_with("0.2.") {
        return Ok(());
    }
    Err(wasmtime::Error::msg(format!(
        "it uses plugin API {version}; a mod's module can use 0.2 only"
    )))
}

/// A native library without the plugin API, on a store of its own.
fn load_native(
    setup: &Setup,
    path: &Path,
    state: PluginHostState,
) -> wasmtime::Result<ServerModule> {
    // SAFETY: a module of a mod the server operator enabled, like a native plugin in `plugins/`.
    let exports = unsafe { mod_module::load_native_sequential(path) }?;
    Ok(ServerModule::Native {
        store: Arc::new(Mutex::new(Store::new(&setup.native_engine, state))),
        exports,
    })
}

impl Setup {
    fn new(mods_dir: &Path) -> wasmtime::Result<Self> {
        let cache_dir = mods_dir.join(".cache").join("components");
        std::fs::create_dir_all(&cache_dir)?;
        let mut config = runtime::engine_config(&cache_dir)?;
        config.epoch_interruption(true);
        let engine = Engine::new(&config)?;
        spawn_epoch_ticker(&engine)?;
        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p3::add_to_linker(&mut linker)?;
        wasmtime_wasi_http::p3::add_to_linker(&mut linker)?;
        crate::mod_api::add_to_linker(&mut linker)?;
        let mut plugin_linker = linker.clone();
        crate::add_to_linker(&mut plugin_linker)?;
        Ok(Self {
            engine,
            native_engine: Engine::new(&wasmtime::Config::new())?,
            cache_dir,
            data_dir: mods_dir.parent().unwrap_or(mods_dir).join("config"),
            linker,
            plugin_linker,
        })
    }
}

/// Advances `engine`'s epoch every [`mod_module::EPOCH`] while a module or store still holds
/// the engine.
fn spawn_epoch_ticker(engine: &Engine) -> std::io::Result<()> {
    let engine = engine.weak();
    std::thread::Builder::new()
        .name("mod-epoch".to_owned())
        .spawn(move || {
            while let Some(engine) = engine.upgrade() {
                engine.increment_epoch();
                drop(engine);
                std::thread::sleep(mod_module::EPOCH);
            }
        })
        .map(drop)
}

/// Works off a module's queue of packets, one `receive` at a time, until its receiver is gone.
fn spawn_receiver(server: &Server, module: Weak<Running>, mut packets: mpsc::Receiver<Incoming>) {
    server.spawn_task(async move {
        // A failed call was logged; later ones stay quiet.
        let mut warned = false;
        while let Some(incoming) = packets.recv().await {
            let Some(running) = module.upgrade() else {
                break;
            };
            if running.off.load(Ordering::Relaxed) {
                break;
            }
            let received = running
                .module
                .receive(incoming.player, incoming.channel, incoming.packet)
                .await;
            if let Err(error) = received
                && !std::mem::replace(&mut warned, true)
            {
                warn!("{}: channel `receive` failed: {error:#}", running.label);
            }
        }
    });
}

/// Ends a module: `shutdown` (when `started`: its `init` went through), then the plugin's
/// `on-unload` and what it registered.
async fn stop_module(server: &Arc<Server>, channels: &Channels, running: &Running, started: bool) {
    running.off.store(true, Ordering::SeqCst);
    let look = running
        .look
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some(look) = look {
        channels.look.unregister(&look);
    }
    let receiver = running
        .receiver
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some(receiver) = receiver {
        channels.defined.unregister(&receiver);
    }
    // A module whose `init` failed gets no `shutdown`; its plugin side still ends.
    if started && let Err(error) = running.module.shutdown().await {
        warn!(
            "Zip mod module {}: shutdown failed: {error:#}",
            running.label
        );
    }
    if let Some(plugin) = running.module.wasm_plugin() {
        if let Some(context) = &running.context {
            let unloaded = runtime::on_unload(plugin, Arc::clone(context)).await;
            if let Err(error) = unloaded.map_err(|error| format!("{error:#}")).flatten() {
                warn!(
                    "Zip mod module {}: on-unload failed: {error}",
                    running.label
                );
            }
            server.plugin_manager.release_context(context).await;
        } else if let Err(error) = plugin
            .store
            .shutdown(|_guest| Box::pin(async { Ok(()) }))
            .await
        {
            warn!(
                "Zip mod module {}: store did not stop: {error:#}",
                running.label
            );
        }
    }
}

impl WasmModHost {
    fn prepare_once(&self) -> Result<(), String> {
        let mods = match pumpkin_mod::prepare_server(&self.config) {
            Ok(mods) => mods,
            Err(error @ ModError::Dependencies(_)) => return Err(error.to_string()),
            Err(error) => {
                error!("Zip mods: {error}");
                Vec::new()
            }
        };
        // `prepare_server` registered the mods' data; without mods, only ids added otherwise.
        let hello = if mods.is_empty() {
            Hello {
                mods: Vec::new(),
                channels: Vec::new(),
                fingerprint: pumpkin_mod::registry::fingerprint(),
            }
        } else {
            Hello::local()
        };
        *self.hello.lock().unwrap_or_else(PoisonError::into_inner) = hello;
        *self.prepared.lock().unwrap_or_else(PoisonError::into_inner) = mods;
        Ok(())
    }
}

impl ModHost for WasmModHost {
    fn prepare(&self) -> Result<(), String> {
        self.prepare_result
            .get_or_init(|| self.prepare_once())
            .clone()
    }

    fn login_query(&self) -> Option<LoginQuery> {
        let hello = self.hello.lock().unwrap_or_else(PoisonError::into_inner);
        hello.needs_check().then(|| LoginQuery {
            channel: mods_proto::CHANNEL.to_owned(),
            data: hello.encode(),
        })
    }

    fn check_login(&self, player: uuid::Uuid, answer: Option<&[u8]>) -> Result<(), String> {
        let outcome = mods_proto::check(
            &self.hello.lock().unwrap_or_else(PoisonError::into_inner),
            answer,
        )?;
        self.channels.defined.login(player, outcome);
        Ok(())
    }

    fn login_aborted(&self, player: uuid::Uuid) {
        self.channels.defined.abort(player);
    }

    fn start<'a>(&'a self, server: &'a Arc<Server>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.channels.register(server);
            let mods =
                std::mem::take(&mut *self.prepared.lock().unwrap_or_else(PoisonError::into_inner));
            self.start_all(server, &mods).await;
        })
    }

    fn tick(&self, server: &Arc<Server>) {
        crate::scheduler::tick(&self.task_scheduler, server);
        let tick = self.ticks.fetch_add(1, Ordering::Relaxed);
        for running in self.running() {
            if running.off.load(Ordering::Relaxed) || running.busy.swap(true, Ordering::AcqRel) {
                continue;
            }
            server.spawn_task(async move {
                // Stopped since: `shutdown` may have run.
                if running.off.load(Ordering::SeqCst) {
                    running.busy.store(false, Ordering::Release);
                    return;
                }
                if let Err(error) = running.module.tick(tick).await
                    && !running.off.swap(true, Ordering::SeqCst)
                {
                    error!(
                        "Zip mod module {}: tick failed, the module is off: {error:#}",
                        running.label
                    );
                }
                running.busy.store(false, Ordering::Release);
            });
        }
    }

    fn stop<'a>(&'a self, server: &'a Arc<Server>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let modules =
                std::mem::take(&mut *self.modules.lock().unwrap_or_else(PoisonError::into_inner));
            // Dependents first: mods start in dependency order.
            for running in modules.iter().rev() {
                stop_module(server, &self.channels, running, true).await;
            }
            self.channels.unregister(server);
        })
    }
}

/// A module's `look/provider` as a [`LookProvider`].
struct ModLook {
    module: Weak<Running>,
    source: String,
    /// A failed call was logged; later ones stay quiet.
    warned: AtomicBool,
}

impl LookProvider for ModLook {
    fn source(&self) -> &str {
        &self.source
    }

    fn gather(&self, player: uuid::Uuid, target: Target) -> PluginFuture<'_, Option<Gathered>> {
        Box::pin(async move {
            let running = self.module.upgrade()?;
            if running.off.load(Ordering::Relaxed) {
                return None;
            }
            match running.module.gather(player, target).await {
                Ok(gathered) => gathered,
                Err(error) => {
                    if !self.warned.swap(true, Ordering::Relaxed) {
                        warn!("{}: look `gather` failed: {error:#}", running.label);
                    }
                    None
                }
            }
        })
    }
}
