mod audio;
mod custom_event;
mod java;
mod keycodes;
mod navigator;
mod seer2;
mod trace;
mod ui;

use custom_event::RuffleEvent;

use jni::{
    errors::ThrowRuntimeExAndDefault,
    jni_sig, jni_str,
    objects::{JObject, JString},
    sys::{self, jboolean, jint, jobject},
    Env, EnvUnowned, JavaVM,
};
use keycodes::{android_key_event_to_ruffle_key_descriptor, key_tag_to_key_descriptor};
use std::any::Any;
use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{mpsc, MutexGuard, OnceLock};
use std::time::Duration;
use std::{
    panic,
    sync::{Arc, Mutex},
    thread,
    time::Instant,
};
use wgpu::rwh::{
    AndroidDisplayHandle, DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle,
    RawDisplayHandle,
};

use android_activity::input::{InputEvent, KeyAction, MotionAction};
use android_activity::{AndroidApp, AndroidAppWaker, InputStatus, MainEvent, PollEvent};
use backtrace::Backtrace;
use jni::objects::JClass;

use audio::AAudioAudioBackend;
use std::collections::BTreeMap;
use url::Url;

use ruffle_common::duration::FloatDuration;
use ruffle_core::{
    backend::navigator::OwnedFuture,
    events::{LogicalKey, MouseButton, PlayerEvent, TextControlCode},
    external::{ExternalInterfaceProvider, Value as ExternalValue},
    font::DefaultFont,
    Player, PlayerBuilder, StageAlign, StageScaleMode, ViewportDimensions,
};
use ruffle_frontend_utils::backends::storage::DiskStorageBackend;
use ruffle_frontend_utils::content::PlayingContent;
use ruffle_frontend_utils::{
    backends::navigator::{ExternalNavigatorBackend, FutureSpawner},
    content::ContentDescriptor,
};

use crate::navigator::{find_web_url_in_text, AndroidNavigatorBackend, AndroidNavigatorInterface};
use crate::trace::FileLogBackend;
use crate::ui::AndroidUiBackend;
use java::JavaInterface;
use ruffle_render::quality::StageQuality;
use ruffle_render_wgpu::{backend::WgpuRenderBackend, target::SwapChainTarget};

thread_local! {
    #[allow(clippy::missing_const_for_thread_local)]
    static SUPPRESS_PANIC_CALLBACK: Cell<bool> = const { Cell::new(false) };
}

/// A unique identifier for a given `Player` instance.
/// Used to track which player any currently executing future is bound to.
#[derive(Copy, Clone, Eq, PartialEq)]
struct PlayerId(i64);

impl PlayerId {
    fn new() -> Self {
        use std::sync::atomic::{AtomicI64, Ordering};

        static NEXT: AtomicI64 = AtomicI64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        assert!(id >= 0, "PlayerId overflowed!");
        Self(id)
    }
}

/// A `Player`-bound future that is currently running.
pub struct PlayerRunnable(async_task::Runnable<PlayerId>);

/// Represents a current Player and any associated state with that player,
/// which may be lost when this Player is closed (dropped)
struct ActivePlayer {
    id: PlayerId,
    player: Arc<Mutex<Player>>,
}

#[derive(Debug)]
struct AndroidDisplayHandleOwner;

impl HasDisplayHandle for AndroidDisplayHandleOwner {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(DisplayHandle::android())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RenderBackendPreference {
    Auto,
    Vulkan,
    OpenGl,
    WebView,
}

impl RenderBackendPreference {
    fn from_key(key: &str) -> Self {
        match key {
            "auto" => Self::Auto,
            "opengl" => Self::OpenGl,
            "webview" => Self::WebView,
            _ => Self::Vulkan,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Vulkan => "vulkan",
            Self::OpenGl => "opengl",
            Self::WebView => "webview",
        }
    }

    fn backends(self) -> wgpu::Backends {
        match self {
            Self::Auto => wgpu::Backends::PRIMARY,
            Self::Vulkan => wgpu::Backends::VULKAN,
            Self::OpenGl => wgpu::Backends::GL,
            Self::WebView => wgpu::Backends::empty(),
        }
    }
}

#[derive(Clone)]
pub struct EventSender {
    sender: Sender<RuffleEvent>,
    waker: AndroidAppWaker,
}

impl EventSender {
    pub fn send(&self, event: RuffleEvent) {
        if self.sender.send(event).is_ok() {
            self.waker.wake();
        }
    }
}

/// A bare-bones executor that schedules tasks on the winit event loop.
struct AndroidExecutor {
    event_loop: EventSender,
    player_id: PlayerId,
}

impl<E: std::error::Error + 'static> FutureSpawner<E> for AndroidExecutor {
    fn spawn(&self, future: OwnedFuture<(), E>) {
        // Discard any errors.
        let future = async {
            if let Err(e) = future.await {
                tracing::error!("Async error: {}", e);
            }
        };

        let event_loop = self.event_loop.clone();
        let scheduler = move |task| {
            let event = RuffleEvent::TaskPoll(PlayerRunnable(task));
            event_loop.send(event)
        };

        let (runnable, task) = async_task::Builder::new()
            .metadata(self.player_id)
            .spawn_local(|_| future, scheduler);

        // The future should run in the background.
        task.detach();
        // Immediately schedule the future to be polled for the first time.
        runnable.schedule();
    }
}

fn panic_payload_message(payload: &(dyn Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&'static str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

fn catch_recoverable_panic<F, R>(f: F) -> Result<R, Box<dyn Any + Send>>
where
    F: FnOnce() -> R,
{
    SUPPRESS_PANIC_CALLBACK.with(|flag| {
        let previous = flag.replace(true);
        let result = panic::catch_unwind(panic::AssertUnwindSafe(f));
        flag.set(previous);
        result
    })
}

struct AndroidExternalInterfaceProvider;

impl ExternalInterfaceProvider for AndroidExternalInterfaceProvider {
    fn call_method(
        &self,
        context: &mut ruffle_core::context::UpdateContext<'_>,
        name: &str,
        args: &[ExternalValue],
    ) -> ExternalValue {
        let args_json = external_values_to_json(args);
        let url = find_external_url(name, args);
        log::debug!("ExternalInterface.call: {name} {args_json}");
        handle_external_interface_call(name, &args_json, url.as_deref());
        emulate_page_external_method(context, name).unwrap_or(ExternalValue::Undefined)
    }

    fn on_callback_available(&self, name: &str) {
        log::info!("ExternalInterface callback registered: {name}");
    }

    fn get_id(&self) -> Option<String> {
        Some("ruffle_android".to_string())
    }
}

fn external_values_to_json(values: &[ExternalValue]) -> String {
    let mut output = String::from("[");
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            output.push(',');
        }
        output.push_str(&external_value_to_json(value));
    }
    output.push(']');
    output
}

fn external_value_to_json(value: &ExternalValue) -> String {
    match value {
        ExternalValue::Undefined | ExternalValue::Null => "null".to_string(),
        ExternalValue::Bool(value) => value.to_string(),
        ExternalValue::Number(value) => value.to_string(),
        ExternalValue::String(value) => json_quote(value),
        ExternalValue::List(values) => external_values_to_json(values),
        ExternalValue::Object(values) => {
            let mut output = String::from("{");
            for (index, (key, value)) in values.iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                output.push_str(&json_quote(key));
                output.push(':');
                output.push_str(&external_value_to_json(value));
            }
            output.push('}');
            output
        }
    }
}

fn json_quote(value: &str) -> String {
    let mut output = String::from("\"");
    for character in value.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            character => output.push(character),
        }
    }
    output.push('"');
    output
}

fn find_external_url(name: &str, args: &[ExternalValue]) -> Option<String> {
    find_web_url_in_text(name).or_else(|| args.iter().find_map(find_external_value_url))
}

fn find_external_value_url(value: &ExternalValue) -> Option<String> {
    match value {
        ExternalValue::String(value) => find_web_url_in_text(value),
        ExternalValue::List(values) => values.iter().find_map(find_external_value_url),
        ExternalValue::Object(values) => values.iter().find_map(|(key, value)| {
            find_web_url_in_text(key).or_else(|| find_external_value_url(value))
        }),
        _ => None,
    }
}

fn emulate_page_external_method(
    context: &ruffle_core::context::UpdateContext<'_>,
    name: &str,
) -> Option<ExternalValue> {
    match external_method_name(name) {
        "getHostname" => root_movie_url(context)
            .and_then(|url| url.host_str().map(|host| host.to_string()))
            .map(ExternalValue::String),
        "getUrlParams" => Some(ExternalValue::Object(root_movie_query_params(context))),
        "getSessionID" | "get_sid" => Some(
            root_movie_query_param(context, "sid")
                .map(ExternalValue::String)
                .unwrap_or(ExternalValue::Undefined),
        ),
        "getSign" => Some(
            root_movie_query_param(context, "sign")
                .map(ExternalValue::String)
                .unwrap_or(ExternalValue::Undefined),
        ),
        "getAd" => Some(ExternalValue::String("none".to_string())),
        "is7k7kPlatform" => Some(ExternalValue::Bool(false)),
        "addFav" | "addBookmark" => Some(ExternalValue::Bool(false)),
        _ => None,
    }
}

fn external_method_name(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

fn root_movie_query_param(
    context: &ruffle_core::context::UpdateContext<'_>,
    key: &str,
) -> Option<String> {
    root_movie_url(context)?
        .query_pairs()
        .find_map(|(name, value)| (name == key).then(|| value.into_owned()))
}

fn root_movie_query_params(
    context: &ruffle_core::context::UpdateContext<'_>,
) -> BTreeMap<String, ExternalValue> {
    root_movie_url(context)
        .map(|url| {
            url.query_pairs()
                .map(|(key, value)| (key.into_owned(), ExternalValue::String(value.into_owned())))
                .collect()
        })
        .unwrap_or_default()
}

fn root_movie_url(context: &ruffle_core::context::UpdateContext<'_>) -> Option<Url> {
    Url::parse(context.root_swf.url()).ok()
}

struct ActivePlayerConfig<'a> {
    movie_url: &'a str,
    event_loop: EventSender,
    android_storage_dir: &'a Path,
    trace_output: Option<&'a Path>,
    render_backend: RenderBackendPreference,
    render_scale: f64,
    stage_quality: StageQuality,
}

fn create_active_player(
    app: &AndroidApp,
    window: &ndk::native_window::NativeWindow,
    config: ActivePlayerConfig<'_>,
) -> Result<ActivePlayer, String> {
    let ActivePlayerConfig {
        movie_url,
        event_loop,
        android_storage_dir,
        trace_output,
        render_backend,
        render_scale,
        stage_quality,
    } = config;
    let dimensions = viewport_dimensions_for_backend(app, window, render_backend, render_scale);
    ruffle_render_wgpu::set_configured_max_msaa(Some(2));
    let renderer = create_render_backend(window, dimensions, render_backend)?;
    renderer.set_soft_filter_scale(75);
    let movie_url = movie_url.to_owned();
    let movie_url_parsed =
        Url::parse(&movie_url).map_err(|error| format!("Invalid movie URL: {error}"))?;
    let player_id = PlayerId::new();

    let future_spawner = AndroidExecutor {
        event_loop,
        player_id,
    };

    let navigator =
        AndroidNavigatorBackend::new(ExternalNavigatorBackend::new_with_environment_proxies(
            movie_url_parsed.clone(),
            None,
            None,
            future_spawner,
            None,
            false,
            false,
            Default::default(),
            ruffle_core::backend::navigator::SocketMode::Allow,
            Rc::new(PlayingContent::DirectFile(ContentDescriptor::new_remote(
                movie_url_parsed,
            ))),
            AndroidNavigatorInterface,
        ));

    let active_player = ActivePlayer {
        id: player_id,
        player: PlayerBuilder::new()
            .with_renderer(renderer)
            .with_audio(
                AAudioAudioBackend::new()
                    .map_err(|error| format!("Failed to initialize audio: {error}"))?,
            )
            .with_storage(Box::new(DiskStorageBackend::new(
                android_storage_dir.to_path_buf(),
            )))
            .with_ui(AndroidUiBackend::new())
            .with_navigator(navigator)
            .with_external_interface(Box::new(AndroidExternalInterfaceProvider))
            .with_log(FileLogBackend::new(trace_output))
            .with_video(ruffle_video_software::backend::SoftwareVideoBackend::new())
            .with_letterbox(ruffle_core::config::Letterbox::On)
            .with_quality(stage_quality)
            .with_viewport_dimensions(dimensions.width, dimensions.height, dimensions.scale_factor)
            .with_align(StageAlign::empty(), true)
            .with_scale_mode(StageScaleMode::ShowAll, true)
            .with_fullscreen(true)
            .build(),
    };

    {
        let mut player_lock = active_player
            .player
            .lock()
            .map_err(|error| format!("Failed to lock player during startup: {error}"))?;
        set_android_default_fonts(&mut player_lock);
        player_lock.fetch_root_movie(movie_url, Vec::new(), Box::new(|_| {}));
        player_lock.set_is_playing(true);
    }

    Ok(active_player)
}

fn create_render_backend(
    window: &ndk::native_window::NativeWindow,
    dimensions: ViewportDimensions,
    render_backend: RenderBackendPreference,
) -> Result<WgpuRenderBackend<SwapChainTarget>, String> {
    let mut last_error = String::from("unknown error");

    for attempt in 1..=5 {
        let raw_window_handle = match window.window_handle() {
            Ok(handle) => handle.into(),
            Err(error) => {
                last_error = format!("Window handle unavailable: {error:?}");
                break;
            }
        };

        let result = catch_recoverable_panic(|| unsafe {
            WgpuRenderBackend::for_window_unsafe(
                wgpu::SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle: Some(
                        RawDisplayHandle::Android(AndroidDisplayHandle::new()),
                    ),
                    raw_window_handle,
                },
                (dimensions.width, dimensions.height),
                render_backend.backends(),
                wgpu::PowerPreference::HighPerformance,
                Some(Box::new(AndroidDisplayHandleOwner)),
            )
        });

        match result {
            Ok(Ok(renderer)) => return Ok(renderer),
            Ok(Err(error)) => {
                last_error = format!("{error:?}");
                log::warn!("Render surface creation attempt {attempt} failed: {last_error}");
            }
            Err(payload) => {
                last_error = format!(
                    "panic while creating render surface: {}",
                    panic_payload_message(payload.as_ref())
                );
                log::warn!("Render surface creation attempt {attempt} panicked: {last_error}");
            }
        }

        thread::sleep(Duration::from_millis(120));
    }

    Err(last_error)
}

fn recreate_player_surface(
    app: &AndroidApp,
    active_player: &ActivePlayer,
    window: &ndk::native_window::NativeWindow,
    render_backend: RenderBackendPreference,
    render_scale: f64,
) -> bool {
    if window.width() <= 0 || window.height() <= 0 {
        log::warn!(
            "Skipping surface recreation for invalid window size: {} x {}",
            window.width(),
            window.height()
        );
        return false;
    }

    let raw_window_handle = match window.window_handle() {
        Ok(handle) => handle.into(),
        Err(error) => {
            log::warn!("Skipping surface recreation; window handle unavailable: {error:?}");
            return false;
        }
    };

    let mut player_lock = match active_player.player.lock() {
        Ok(player) => player,
        Err(error) => {
            log::warn!("Skipping surface recreation; player lock is poisoned: {error}");
            return false;
        }
    };

    let Some(renderer) =
        <dyn Any>::downcast_mut::<WgpuRenderBackend<SwapChainTarget>>(player_lock.renderer_mut())
    else {
        log::warn!("Skipping surface recreation; renderer backend type is unexpected");
        return false;
    };

    let result = catch_recoverable_panic(|| unsafe {
        renderer.recreate_surface_unsafe(
            wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Some(RawDisplayHandle::Android(AndroidDisplayHandle::new())),
                raw_window_handle,
            },
            render_surface_size_for_backend(window, render_backend, render_scale),
        )
    });

    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            log::warn!("Failed to recreate render surface: {error:?}");
            return false;
        }
        Err(payload) => {
            log::warn!(
                "Panic while recreating render surface: {}",
                panic_payload_message(payload.as_ref())
            );
            return false;
        }
    }

    player_lock.set_viewport_dimensions(viewport_dimensions_for_backend(
        app,
        window,
        render_backend,
        render_scale,
    ));
    true
}

fn set_audio_output(active_player: &ActivePlayer, enabled: bool, current_enabled: &mut bool) {
    if *current_enabled == enabled {
        return;
    }

    let mut player_lock = match active_player.player.lock() {
        Ok(player) => player,
        Err(error) => {
            log::warn!("Skipping audio output change; player lock is poisoned: {error}");
            return;
        }
    };

    let Some(audio) = <dyn Any>::downcast_mut::<AAudioAudioBackend>(player_lock.audio_mut()) else {
        log::warn!("Skipping audio output change; audio backend type is unexpected");
        return;
    };

    if enabled {
        audio.resume_output();
    } else {
        audio.pause_output();
    }
    *current_enabled = enabled;
}

fn run(app: AndroidApp) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("Failed to create Tokio runtime");
    let _runtime_guard = runtime.enter();

    let mut last_frame_time = Instant::now();
    let mut next_frame_time = Some(Instant::now());
    let mut fps_frame_count = 0_u32;
    let mut fps_last_time = Instant::now();
    let mut last_reported_fps: Option<u32> = None;
    let mut has_pending_events = false;
    let mut cached_surface_metrics: Option<((i32, i32), (i32, i32))> = None;
    let mut quit = false;
    let (sender, receiver) = mpsc::channel::<RuffleEvent>();
    let mut native_window: Option<ndk::native_window::NativeWindow> = None;
    let mut playerbox: Option<ActivePlayer> = None;
    let mut app_resumed = true;
    let mut surface_attached = false;
    let mut audio_output_enabled = false;
    let sender = EventSender {
        sender,
        waker: app.create_waker(),
    };

    log::info!("Starting event loop...");
    let _current_app_guard = CurrentAppGuard::set(app.clone());
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut sys::JavaVM) };
    // This is a global reference, so it can only be borrowed, not wrapped as a local one.
    let activity_raw = app.activity_as_ptr() as jobject;
    let stage_quality = StageQuality::High;
    let mut hover_click_mode = false;

    let (
        trace_output,
        swf_uri,
        android_storage_dir,
        android_app_data_dir,
        render_backend,
        render_scale,
    ) = vm
        .attach_current_thread(|env| -> jni::errors::Result<_> {
            let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw) }?;
            let trace_output = JavaInterface::get_trace_output(env, &activity);
            let swf_uri = JavaInterface::get_swf_uri(env, &activity);
            let android_storage_dir = JavaInterface::get_android_data_storage_dir(env, &activity);
            let android_app_data_dir = JavaInterface::get_android_app_data_dir(env, &activity);
            let render_backend = RenderBackendPreference::from_key(
                &JavaInterface::get_render_backend(env, &activity),
            );
            let render_scale =
                sanitize_render_scale(JavaInterface::get_render_scale(env, &activity));
            let _ = unsafe {
                env.set_rust_field(&*activity, jni_str!("eventLoopHandle"), sender.clone())
            };
            // Lets reqwest verify server certificates using Android's trust store.
            let context = env.new_local_ref(&*activity)?;
            rustls_platform_verifier::android::init_with_env(env, context)?;
            Ok((
                trace_output,
                swf_uri,
                android_storage_dir,
                android_app_data_dir,
                render_backend,
                render_scale,
            ))
        })
        .expect("JNI calls on the main thread must succeed");
    log::info!("Render backend preference: {}", render_backend.key());
    log::info!("Render resolution scale: {:.2}", render_scale);
    if render_backend == RenderBackendPreference::OpenGl && render_scale < 1.0 {
        log::warn!(
            "OpenGL ES backend requires native Android surface size; resolution scale will be ignored"
        );
    }

    let external_movie_url = swf_uri.filter(|uri| !uri.is_empty());
    if let Some(uri) = external_movie_url.as_ref() {
        log::info!("Loading movie from Android intent: {uri}");
    }
    let needs_local_server =
        external_movie_url.is_none() || render_backend == RenderBackendPreference::WebView;
    let seer2_server = if !needs_local_server {
        None
    } else {
        let load_failure_notifier: seer2::LoadFailureNotifier =
            Arc::new(|message| show_load_failure(&message));
        match seer2::HttpServer::start(android_app_data_dir, Some(load_failure_notifier)) {
            Ok(server) => Some(server),
            Err(err) => {
                let message = format!(
                    "\u{6e38}\u{620f}\u{52a0}\u{8f7d}\u{5931}\u{8d25}\u{ff0c}\u{8bf7}\u{68c0}\u{67e5}\u{7f51}\u{7edc}\u{540e}\u{91cd}\u{8bd5}\u{3002}\n{}",
                    err
                );
                log::error!("Failed to start Seer2 local server: {}", err);
                show_load_failure(&message);
                None
            }
        }
    };
    let root_movie_url =
        external_movie_url.or_else(|| seer2_server.as_ref().map(|server| server.movie_url()));
    if render_backend == RenderBackendPreference::WebView {
        if let (Some(server), Some(movie_url)) = (seer2_server.as_ref(), root_movie_url.as_ref()) {
            show_web_renderer(&server.web_renderer_url(movie_url));
        } else {
            log::warn!("Root movie URL is unavailable; WebView renderer not started");
        }
    }
    if let Some(server) = seer2_server.as_ref() {
        start_server_metrics_overlay(server.metrics(), server.shutdown_token());
    }

    while !quit {
        let mut needs_redraw = false;
        let can_tick = playerbox.is_some();
        let poll_timeout = if has_pending_events {
            Duration::ZERO
        } else if can_tick {
            next_frame_time
                .map(|next| next.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|| Duration::from_millis(100))
        } else {
            Duration::from_millis(100)
        };
        app.poll_events(Some(poll_timeout), |event| {
            match event {
                PollEvent::Main(event) => match event {
                    MainEvent::Destroy => {
                        if let Some(player) = playerbox.as_ref() {
                            if let Ok(mut player_lock) = player.player.lock() {
                                player_lock.flush_shared_objects();
                            }
                        }
                        quit = true;
                    }
                    MainEvent::WindowResized { .. } => {
                        cached_surface_metrics = None;
                        if let Some(player) = playerbox.as_ref() {
                            if let Some(window) = native_window.as_ref() {
                                if let Ok(mut player_lock) = player.player.lock() {
                                    log::info!(
                                        "WindowResized: {} x {}",
                                        window.width(),
                                        window.height()
                                    );
                                    let dimensions = viewport_dimensions_for_backend(
                                        &app,
                                        window,
                                        render_backend,
                                        render_scale,
                                    );
                                    player_lock.set_viewport_dimensions(dimensions);
                                    needs_redraw = true;
                                }
                            } else {
                                log::warn!("Ignoring WindowResized without a native window");
                            }
                        }
                    }
                    MainEvent::Resume { .. } => {
                        app_resumed = true;
                        last_frame_time = Instant::now();
                        next_frame_time = Some(last_frame_time);
                        if let Some(player) = playerbox.as_ref() {
                            if !surface_attached {
                                if let Some(window) = native_window.as_ref() {
                                    surface_attached = recreate_player_surface(
                                        &app,
                                        player,
                                        window,
                                        render_backend,
                                        render_scale,
                                    );
                                    needs_redraw |= surface_attached;
                                }
                            }
                            if surface_attached {
                                set_audio_output(player, true, &mut audio_output_enabled);
                            }
                        }
                    }
                    MainEvent::Pause | MainEvent::Stop => {
                        app_resumed = false;
                        if let Some(player) = playerbox.as_ref() {
                            set_audio_output(player, false, &mut audio_output_enabled);
                        }
                    }
                    MainEvent::InitWindow { .. } => {
                        cached_surface_metrics = None;
                        native_window = app.native_window();
                        let Some(window) = native_window.as_ref() else {
                            log::warn!("Ignoring InitWindow because native_window is unavailable");
                            return;
                        };
                        let dimensions = viewport_dimensions_for_backend(
                            &app,
                            window,
                            render_backend,
                            render_scale,
                        );
                        log::info!(
                            "Init window: {} x {} -> render {} x {} (is existing: {})",
                            window.width(),
                            window.height(),
                            dimensions.width,
                            dimensions.height,
                            playerbox.is_some()
                        );

                        if render_backend == RenderBackendPreference::WebView {
                            log::info!("Init window handled by WebView renderer");
                        } else if let Some(activeplayer) = &playerbox {
                            last_frame_time = Instant::now();
                            next_frame_time = Some(last_frame_time);
                            surface_attached = recreate_player_surface(
                                &app,
                                activeplayer,
                                window,
                                render_backend,
                                render_scale,
                            );
                            needs_redraw |= surface_attached;
                            if app_resumed && surface_attached {
                                set_audio_output(activeplayer, true, &mut audio_output_enabled);
                            }
                        } else if let Some(movie_url) = root_movie_url.as_ref() {
                            match create_active_player(
                                &app,
                                window,
                                ActivePlayerConfig {
                                    movie_url,
                                    event_loop: sender.clone(),
                                    android_storage_dir: &android_storage_dir,
                                    trace_output: trace_output.as_deref(),
                                    render_backend,
                                    render_scale,
                                    stage_quality,
                                },
                            ) {
                                Ok(active_player) => {
                                    surface_attached = true;
                                    playerbox = Some(active_player);
                                    audio_output_enabled = true;
                                    if !app_resumed {
                                        if let Some(player) = playerbox.as_ref() {
                                            set_audio_output(
                                                player,
                                                false,
                                                &mut audio_output_enabled,
                                            );
                                        }
                                    }
                                    last_frame_time = Instant::now();
                                    next_frame_time = Some(Instant::now());

                                    log::info!("MOVIE STARTED");
                                }
                                Err(error) => {
                                    surface_attached = false;
                                    log::error!("Failed to create player: {error}");
                                    show_load_failure(&format!(
                                        "游戏渲染初始化失败，请切换渲染器后重试。\n{error}"
                                    ));
                                }
                            }
                        } else {
                            log::warn!("Root movie URL is unavailable; player not started");
                        }
                    }
                    MainEvent::TerminateWindow { .. } => {
                        cached_surface_metrics = None;
                        if let Some(player) = playerbox.as_ref() {
                            set_audio_output(player, false, &mut audio_output_enabled);
                        }
                        surface_attached = false;
                        native_window = None;
                    }
                    MainEvent::InputAvailable => {
                        if let Ok(mut inputs) = app.input_events_iter() {
                            let mut pending_mouse_move: Option<(f64, f64)> = None;
                            let flush_pending_move =
                                |pending: &mut Option<(f64, f64)>,
                                 playerbox: &Option<ActivePlayer>| {
                                    if let Some((mx, my)) = pending.take() {
                                        if let Some(player) = playerbox.as_ref() {
                                            if let Ok(mut player) = player.player.lock() {
                                                player.handle_event(PlayerEvent::MouseMove {
                                                    x: mx,
                                                    y: my,
                                                });
                                            }
                                        }
                                    }
                                };

                            while inputs.next(|input| match input {
                                InputEvent::MotionEvent(event) => {
                                    let Some(window) = native_window.as_ref() else {
                                        return InputStatus::Unhandled;
                                    };
                                    let (coords, view_size) = match cached_surface_metrics {
                                        Some(metrics) if metrics.1 .0 > 0 && metrics.1 .1 > 0 => {
                                            metrics
                                        }
                                        _ => {
                                            let coords = get_loc_in_window(&app);
                                            let Ok(view_size) = get_view_size(&app) else {
                                                return InputStatus::Unhandled;
                                            };
                                            if view_size.0 <= 0 || view_size.1 <= 0 {
                                                return InputStatus::Unhandled;
                                            }
                                            let metrics = (coords, view_size);
                                            cached_surface_metrics = Some(metrics);
                                            metrics
                                        }
                                    };
                                    let pointer = event.pointer_index();
                                    let pointer = event.pointer_at_index(pointer);
                                    let mut x = pointer.x() as f64 - coords.0 as f64;
                                    let mut y = pointer.y() as f64 - coords.1 as f64;
                                    let (render_width, render_height) =
                                        render_surface_size_for_backend(
                                            window,
                                            render_backend,
                                            render_scale,
                                        );
                                    x = x * render_width as f64 / view_size.0 as f64;
                                    y = y * render_height as f64 / view_size.1 as f64;
                                    match event.action() {
                                        MotionAction::Move => {
                                            pending_mouse_move = Some((x, y));
                                        }
                                        action => {
                                            let ruffle_event = match action {
                                                MotionAction::Down
                                                | MotionAction::PointerDown
                                                | MotionAction::ButtonPress
                                                    if hover_click_mode =>
                                                {
                                                    pending_mouse_move = Some((x, y));
                                                    return InputStatus::Handled;
                                                }
                                                MotionAction::Down
                                                | MotionAction::PointerDown
                                                | MotionAction::ButtonPress => {
                                                    PlayerEvent::MouseDown {
                                                        x,
                                                        y,
                                                        button: MouseButton::Left, // TODO
                                                        index: None,               // TODO
                                                    }
                                                }
                                                MotionAction::Up
                                                | MotionAction::PointerUp
                                                | MotionAction::ButtonRelease
                                                    if hover_click_mode =>
                                                {
                                                    pending_mouse_move = Some((x, y));
                                                    return InputStatus::Handled;
                                                }
                                                MotionAction::Up
                                                | MotionAction::PointerUp
                                                | MotionAction::ButtonRelease => {
                                                    PlayerEvent::MouseUp {
                                                        x,
                                                        y,
                                                        button: MouseButton::Left, // TODO
                                                    }
                                                }
                                                _ => return InputStatus::Unhandled,
                                            };

                                            flush_pending_move(&mut pending_mouse_move, &playerbox);
                                            if let Some(player) = playerbox.as_ref() {
                                                if let Ok(mut player) = player.player.lock() {
                                                    player.handle_event(ruffle_event);
                                                }
                                            }
                                        }
                                    }

                                    InputStatus::Handled
                                }
                                InputEvent::KeyEvent(event) => {
                                    flush_pending_move(&mut pending_mouse_move, &playerbox);
                                    if let Some(player) = playerbox.as_ref() {
                                        let Some(key_descriptor) =
                                            android_key_event_to_ruffle_key_descriptor(event)
                                        else {
                                            return InputStatus::Unhandled;
                                        };
                                        let down;
                                        let ruffle_event = match event.action() {
                                            KeyAction::Down => {
                                                down = true;
                                                PlayerEvent::KeyDown {
                                                    key: key_descriptor,
                                                }
                                            }
                                            KeyAction::Up => {
                                                down = false;
                                                PlayerEvent::KeyUp {
                                                    key: key_descriptor,
                                                }
                                            }
                                            _ => return InputStatus::Unhandled,
                                        };
                                        if let Ok(mut player_lock) = player.player.lock() {
                                            player_lock.handle_event(ruffle_event);

                                            // TODO: Use `KeyEvent.unicode_char` when it's available:
                                            // https://github.com/rust-mobile/android-activity/issues/183
                                            if down {
                                                if let LogicalKey::Character(c) =
                                                    key_descriptor.logical_key
                                                {
                                                    let event =
                                                        PlayerEvent::TextInput { codepoint: c };
                                                    player_lock.handle_event(event);
                                                }
                                            }
                                        }

                                        needs_redraw = true;
                                    }

                                    InputStatus::Handled
                                }
                                _ => InputStatus::Unhandled,
                            }) {}
                            flush_pending_move(&mut pending_mouse_move, &playerbox);
                        }
                    }
                    _ => {} // Something else happened but it's probably not important for now.
                },
                PollEvent::Wake => {} // A task tried to wake us, we'll recv it below
                PollEvent::Timeout => {} // No events happened, we'll tick as normal below
                _ => {}               // Unknown future event
            }
        });

        let mut processed_events = 0_usize;
        for _ in 0..256 {
            let event = match receiver.try_recv() {
                Ok(event) => event,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => break,
            };
            processed_events += 1;

            match event {
                RuffleEvent::TaskPoll(task) => {
                    // Only run the task if it matches our current player;
                    // otherwise it is stale, and should be cancelled (which
                    // happens implicitly on drop).
                    if let Some(player) = playerbox.as_ref() {
                        if *task.0.metadata() == player.id {
                            task.0.run();
                        }
                    }
                }
                RuffleEvent::VirtualKeyEvent {
                    down,
                    key_descriptor,
                } => {
                    if let Some(player) = playerbox.as_ref() {
                        let Ok(mut player_lock) = player.player.lock() else {
                            log::warn!("Skipping virtual key event; player lock is poisoned");
                            continue;
                        };
                        let event = if down {
                            PlayerEvent::KeyDown {
                                key: key_descriptor,
                            }
                        } else {
                            PlayerEvent::KeyUp {
                                key: key_descriptor,
                            }
                        };
                        player_lock.handle_event(event);

                        if down {
                            // TODO: Add shift/capslock and pass in uppercase characters accordingly
                            if let LogicalKey::Character(c) = key_descriptor.logical_key {
                                let event = PlayerEvent::TextInput { codepoint: c };
                                player_lock.handle_event(event);
                            }
                        }
                    }
                }
                RuffleEvent::TextInput(text) => {
                    if let Some(player) = playerbox.as_ref() {
                        if let Ok(mut player) = player.player.lock() {
                            for codepoint in text.chars() {
                                player.handle_event(PlayerEvent::TextInput { codepoint });
                            }
                        } else {
                            log::warn!("Skipping text input; player lock is poisoned");
                        }
                    }
                }
                RuffleEvent::TextControl { code, repeat_count } => {
                    if let Some(player) = playerbox.as_ref() {
                        if let Ok(mut player) = player.player.lock() {
                            for _ in 0..repeat_count.max(1) {
                                if matches!(code, TextControlCode::Backspace) {
                                    if let Some(key) = key_tag_to_key_descriptor("BACKSPACE") {
                                        player.handle_event(PlayerEvent::KeyDown { key });
                                        player.handle_event(PlayerEvent::KeyUp { key });
                                    }
                                }
                                player.handle_event(PlayerEvent::TextControl { code });
                            }
                        } else {
                            log::warn!("Skipping text control input; player lock is poisoned");
                        }
                    }
                }
                RuffleEvent::RunContextMenuCallback(index) => {
                    if let Some(player) = playerbox.as_ref() {
                        if let Ok(mut player) = player.player.lock() {
                            player.run_context_menu_callback(index);
                        } else {
                            log::warn!("Skipping context menu callback; player lock is poisoned");
                        }
                    }
                }
                RuffleEvent::ClearContextMenu => {
                    if let Some(player) = playerbox.as_ref() {
                        if let Ok(mut player) = player.player.lock() {
                            player.clear_custom_menu_items();
                        } else {
                            log::warn!("Skipping context menu clear; player lock is poisoned");
                        }
                    }
                }
                RuffleEvent::RequestContextMenu => {
                    if let Some(player) = playerbox.as_ref() {
                        log::warn!("preparing context menu!");
                        let items = match player.player.lock() {
                            Ok(mut player) => player.prepare_context_menu(),
                            Err(error) => {
                                log::warn!(
                                    "Skipping context menu; player lock is poisoned: {error}"
                                );
                                continue;
                            }
                        };
                        if let Err(error) = with_activity(&app, |env, activity| {
                            JavaInterface::show_context_menu(env, activity, &items)
                        }) {
                            log::warn!("Skipping context menu; JVM call failed: {error}");
                        }
                    }
                }
                RuffleEvent::ExternalInterfaceCallback { name, payload } => {
                    if let Some(player) = playerbox.as_ref() {
                        match player.player.lock() {
                            Ok(mut player) => {
                                log::info!(
                                    "Calling ExternalInterface callback {name} with {payload}"
                                );
                                let _ = player.call_internal_interface(
                                    &name,
                                    [ExternalValue::String(payload)],
                                );
                            }
                            Err(error) => {
                                log::warn!(
                                    "Skipping ExternalInterface callback; player lock is poisoned: {error}"
                                );
                            }
                        }
                    } else {
                        log::warn!("Ignoring ExternalInterface callback before player is ready");
                    }
                }
                RuffleEvent::SetHoverClickMode(enabled) => {
                    hover_click_mode = enabled;
                    log::info!("Hover click mode: {enabled}");
                }
            }
        }

        has_pending_events = processed_events == 256;

        let new_time = Instant::now();
        let dt = new_time.duration_since(last_frame_time).as_micros();
        let can_tick = playerbox.is_some();
        let can_render = app_resumed && native_window.is_some() && surface_attached;
        let mut rendered_frame = false;
        if let Some(player) = playerbox.as_ref() {
            if let Ok(mut player) = player.player.lock() {
                if can_tick && dt > 0 {
                    last_frame_time = new_time;
                    player.tick(FloatDuration::from_millis(dt as f64 / 1000.0));
                    next_frame_time = Some(new_time + player.time_til_next_frame());
                    needs_redraw |= player.needs_render();
                    if audio_output_enabled {
                        if let Some(audio) =
                            <dyn Any>::downcast_mut::<AAudioAudioBackend>(player.audio_mut())
                        {
                            audio.recreate_stream_if_needed();
                        } else {
                            log::warn!("Skipping audio stream maintenance; audio backend mismatch");
                        }
                    }
                }
                if can_render && needs_redraw {
                    player.render();
                    rendered_frame = true;
                }
            }
        } else {
            next_frame_time = None;
        }
        if rendered_frame {
            fps_frame_count += 1;
        }
        if playerbox.is_some() {
            let fps_elapsed = new_time.duration_since(fps_last_time);
            if fps_elapsed >= Duration::from_secs(1) {
                let fps = (fps_frame_count as f64 / fps_elapsed.as_secs_f64()).round() as u32;
                if last_reported_fps != Some(fps) {
                    update_fps(&format!("FPS:{fps}"));
                    last_reported_fps = Some(fps);
                }
                fps_frame_count = 0;
                fps_last_time = new_time;
            }
        }
    }

    let _ = vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw) }?;
        // Ensure that we take the EventSender back, or we'll leak it
        let _: jni::errors::Result<EventSender> =
            unsafe { env.take_rust_field(&*activity, jni_str!("eventLoopHandle")) };
        Ok(())
    });
}

#[no_mangle]
#[allow(clippy::missing_safety_doc)]
pub unsafe extern "C" fn Java_rs_ruffle_PlayerActivity_commitText<'local>(
    mut unowned_env: EnvUnowned<'local>,
    this: JObject<'local>,
    text: JString<'local>,
) {
    unowned_env
        .with_env(|env| -> jni::errors::Result<()> {
            let text = match text.try_to_string(env) {
                Ok(text) => text,
                Err(error) => {
                    log::warn!("Ignoring IME text; failed to read Java string: {error}");
                    return Ok(());
                }
            };

            if text.is_empty() {
                return Ok(());
            }

            let event_loop: Result<MutexGuard<EventSender>, _> =
                unsafe { env.get_rust_field(&this, jni_str!("eventLoopHandle")) };
            match event_loop {
                Ok(event_loop) => event_loop.send(RuffleEvent::TextInput(text)),
                Err(error) => {
                    log::warn!("Ignoring IME text before event loop is ready: {error:?}")
                }
            }
            Ok(())
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}

#[no_mangle]
#[allow(clippy::missing_safety_doc)]
pub unsafe extern "C" fn Java_rs_ruffle_PlayerActivity_deleteBackward<'local>(
    mut unowned_env: EnvUnowned<'local>,
    this: JObject<'local>,
    repeat_count: jint,
) {
    unowned_env
        .with_env(|env| -> jni::errors::Result<()> {
            let repeat_count = repeat_count.clamp(1, 8) as u32;
            let event_loop: Result<MutexGuard<EventSender>, _> =
                unsafe { env.get_rust_field(&this, jni_str!("eventLoopHandle")) };
            match event_loop {
                Ok(event_loop) => event_loop.send(RuffleEvent::TextControl {
                    code: TextControlCode::Backspace,
                    repeat_count,
                }),
                Err(error) => {
                    log::warn!("Ignoring backspace before event loop is ready: {error:?}")
                }
            }
            Ok(())
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}

#[no_mangle]
#[allow(clippy::missing_safety_doc)]
pub unsafe extern "C" fn Java_rs_ruffle_PlayerActivity_keydown<'local>(
    mut unowned_env: EnvUnowned<'local>,
    this: JObject<'local>,
    key_tag: JString<'local>,
) {
    unowned_env
        .with_env(|env| -> jni::errors::Result<()> {
            let tag = match key_tag.try_to_string(env) {
                Ok(tag) => tag,
                Err(error) => {
                    log::warn!("Ignoring keydown; failed to read Java string: {error}");
                    return Ok(());
                }
            };

            let event_loop: Result<MutexGuard<EventSender>, _> =
                unsafe { env.get_rust_field(&this, jni_str!("eventLoopHandle")) };
            match event_loop {
                Ok(event_loop) => {
                    if let Some(desc) = key_tag_to_key_descriptor(&tag) {
                        event_loop.send(RuffleEvent::VirtualKeyEvent {
                            down: true,
                            key_descriptor: desc,
                        });
                    }
                }
                Err(error) => log::warn!("Ignoring keydown before event loop is ready: {error:?}"),
            }
            Ok(())
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}

#[no_mangle]
#[allow(clippy::missing_safety_doc)]
pub unsafe extern "C" fn Java_rs_ruffle_PlayerActivity_keyup<'local>(
    mut unowned_env: EnvUnowned<'local>,
    this: JObject<'local>,
    key_tag: JString<'local>,
) {
    unowned_env
        .with_env(|env| -> jni::errors::Result<()> {
            let tag = match key_tag.try_to_string(env) {
                Ok(tag) => tag,
                Err(error) => {
                    log::warn!("Ignoring keyup; failed to read Java string: {error}");
                    return Ok(());
                }
            };

            let event_loop: Result<MutexGuard<EventSender>, _> =
                unsafe { env.get_rust_field(&this, jni_str!("eventLoopHandle")) };
            match event_loop {
                Ok(event_loop) => {
                    if let Some(desc) = key_tag_to_key_descriptor(&tag) {
                        event_loop.send(RuffleEvent::VirtualKeyEvent {
                            down: false,
                            key_descriptor: desc,
                        });
                    }
                }
                Err(error) => log::warn!("Ignoring keyup before event loop is ready: {error:?}"),
            }
            Ok(())
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}

static CURRENT_APP: OnceLock<Mutex<Option<AndroidApp>>> = OnceLock::new();

struct CurrentAppGuard;

impl CurrentAppGuard {
    fn set(app: AndroidApp) -> Self {
        let slot = CURRENT_APP.get_or_init(|| Mutex::new(None));
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(app);
        }
        Self
    }
}

impl Drop for CurrentAppGuard {
    fn drop(&mut self) {
        if let Some(slot) = CURRENT_APP.get() {
            if let Ok(mut guard) = slot.lock() {
                *guard = None;
            }
        }
    }
}

/// Attaches the current thread to the JVM and runs `f` with the JNI environment and the activity.
///
/// Note: The activity can't be taken from `ndk_context`, because since android-activity 0.6.1,
/// that holds the `Application` instead.
pub fn with_activity<T>(
    app: &AndroidApp,
    f: impl FnOnce(&mut Env, &JObject) -> T,
) -> jni::errors::Result<T> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };

    // This is a global reference, so it can only be borrowed, not wrapped as a local one.
    let activity_raw = app.activity_as_ptr() as jobject;

    vm.attach_current_thread(|env| {
        let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw) }?;
        Ok(f(env, &activity))
    })
}

pub(crate) fn with_current_activity<T>(
    f: impl FnOnce(&mut Env, &JObject) -> T,
) -> Result<T, Box<dyn std::error::Error>> {
    let app = CURRENT_APP
        .get()
        .and_then(|slot| slot.lock().ok())
        .and_then(|guard| guard.clone())
        .ok_or_else(|| std::io::Error::other("android activity is not initialized"))?;
    with_activity(&app, f).map_err(Into::into)
}

fn show_load_failure(message: &str) {
    if let Err(err) = with_current_activity(|env, activity| {
        JavaInterface::show_load_failure(env, activity, message);
    }) {
        log::error!("Failed to call load failure dialog: {}", err);
    }
}

fn show_web_renderer(movie_url: &str) {
    if let Err(error) = with_current_activity(|env, activity| {
        JavaInterface::show_web_renderer(env, activity, movie_url);
    }) {
        log::warn!("Skipping WebView renderer; JVM call failed: {error}");
    }
}

pub(crate) fn open_web_login_url(url: &str) {
    if let Err(err) = with_current_activity(|env, activity| {
        JavaInterface::open_web_login(env, activity, url);
    }) {
        log::error!("Failed to call web login: {}", err);
    }
}

fn handle_external_interface_call(name: &str, args: &str, url: Option<&str>) {
    if let Err(err) = with_current_activity(|env, activity| {
        JavaInterface::handle_external_interface_call(env, activity, name, args, url);
    }) {
        log::error!("Failed to call ExternalInterface: {}", err);
    }
}

fn start_server_metrics_overlay(metrics: Arc<seer2::CacheMetrics>, shutdown: Arc<AtomicBool>) {
    thread::spawn(move || {
        let mut last: Option<[u64; 5]> = None;
        while !shutdown.load(Ordering::Relaxed) {
            let counts = metrics.snapshot_counts();
            if last != Some(counts) {
                let text = seer2::CacheMetrics::format_counts(counts);
                update_server_metrics(&text);
                last = Some(counts);
            }
            thread::sleep(Duration::from_millis(500));
        }
    });
}

fn update_server_metrics(text: &str) {
    if let Err(err) = with_current_activity(|env, activity| {
        JavaInterface::update_server_metrics(env, activity, text);
    }) {
        log::debug!("Failed to update server metrics: {}", err);
    }
}

fn update_fps(text: &str) {
    if let Err(err) = with_current_activity(|env, activity| {
        JavaInterface::update_fps(env, activity, text);
    }) {
        log::debug!("Failed to update FPS overlay: {}", err);
    }
}

fn sanitize_render_scale(scale: f32) -> f64 {
    if scale.is_finite() {
        f64::from(scale).clamp(0.25, 1.0)
    } else {
        1.0
    }
}

fn effective_render_scale(render_backend: RenderBackendPreference, render_scale: f64) -> f64 {
    match render_backend {
        RenderBackendPreference::OpenGl | RenderBackendPreference::WebView => 1.0,
        RenderBackendPreference::Auto | RenderBackendPreference::Vulkan => render_scale,
    }
}

fn viewport_dimensions_for_backend(
    app: &AndroidApp,
    window: &ndk::native_window::NativeWindow,
    render_backend: RenderBackendPreference,
    render_scale: f64,
) -> ViewportDimensions {
    viewport_dimensions(
        app,
        window,
        effective_render_scale(render_backend, render_scale),
    )
}

fn viewport_dimensions(
    app: &AndroidApp,
    window: &ndk::native_window::NativeWindow,
    render_scale: f64,
) -> ViewportDimensions {
    let (width, height) = render_surface_size(window, render_scale);
    let scale_factor = app
        .config()
        .density()
        .map(|dpi| dpi as f64 / 160.0)
        .unwrap_or(1.0);

    ViewportDimensions {
        width,
        height,
        scale_factor: scale_factor * render_scale,
    }
}

fn render_surface_size_for_backend(
    window: &ndk::native_window::NativeWindow,
    render_backend: RenderBackendPreference,
    render_scale: f64,
) -> (u32, u32) {
    render_surface_size(window, effective_render_scale(render_backend, render_scale))
}

fn render_surface_size(window: &ndk::native_window::NativeWindow, render_scale: f64) -> (u32, u32) {
    (
        scaled_window_dimension(window.width(), render_scale),
        scaled_window_dimension(window.height(), render_scale),
    )
}

fn scaled_window_dimension(value: i32, render_scale: f64) -> u32 {
    ((value.max(1) as f64 * render_scale).round() as u32).max(1)
}

fn set_android_default_fonts(player: &mut Player) {
    let names = vec![
        "Android CJK".to_string(),
        "宋体".to_string(),
        "SimSun".to_string(),
        "Arial".to_string(),
    ];
    player.set_default_font(DefaultFont::Sans, names.clone());
    player.set_default_font(DefaultFont::Serif, names.clone());
    player.set_default_font(DefaultFont::Typewriter, names.clone());
    player.set_default_font(DefaultFont::JapaneseGothic, names.clone());
    player.set_default_font(DefaultFont::JapaneseGothicMono, names.clone());
    player.set_default_font(DefaultFont::JapaneseMincho, names);
}

#[no_mangle]
#[allow(clippy::missing_safety_doc)]
pub unsafe extern "C" fn Java_rs_ruffle_PlayerActivity_requestContextMenu<'local>(
    mut unowned_env: EnvUnowned<'local>,
    this: JObject<'local>,
) {
    unowned_env
        .with_env(|env| -> jni::errors::Result<()> {
            let event_loop: Result<MutexGuard<EventSender>, _> =
                unsafe { env.get_rust_field(&this, jni_str!("eventLoopHandle")) };
            match event_loop {
                Ok(event_loop) => event_loop.send(RuffleEvent::RequestContextMenu),
                Err(error) => {
                    log::warn!("Ignoring context menu request before event loop: {error:?}")
                }
            }
            Ok(())
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}

#[no_mangle]
#[allow(clippy::missing_safety_doc)]
pub unsafe extern "C" fn Java_rs_ruffle_PlayerActivity_runContextMenuCallback<'local>(
    mut unowned_env: EnvUnowned<'local>,
    this: JObject<'local>,
    index: jint,
) {
    unowned_env
        .with_env(|env| -> jni::errors::Result<()> {
            let event_loop: Result<MutexGuard<EventSender>, _> =
                unsafe { env.get_rust_field(&this, jni_str!("eventLoopHandle")) };
            match event_loop {
                Ok(event_loop) => {
                    event_loop.send(RuffleEvent::RunContextMenuCallback(index as usize))
                }
                Err(error) => {
                    log::warn!("Ignoring context menu callback before event loop: {error:?}")
                }
            }
            Ok(())
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}

#[no_mangle]
#[allow(clippy::missing_safety_doc)]
pub unsafe extern "C" fn Java_rs_ruffle_PlayerActivity_clearContextMenu<'local>(
    mut unowned_env: EnvUnowned<'local>,
    this: JObject<'local>,
) {
    unowned_env
        .with_env(|env| -> jni::errors::Result<()> {
            let event_loop: Result<MutexGuard<EventSender>, _> =
                unsafe { env.get_rust_field(&this, jni_str!("eventLoopHandle")) };
            match event_loop {
                Ok(event_loop) => event_loop.send(RuffleEvent::ClearContextMenu),
                Err(error) => {
                    log::warn!("Ignoring context menu clear before event loop: {error:?}")
                }
            }
            Ok(())
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}

#[no_mangle]
#[allow(clippy::missing_safety_doc)]
pub unsafe extern "C" fn Java_rs_ruffle_PlayerActivity_setHoverClickMode<'local>(
    mut unowned_env: EnvUnowned<'local>,
    this: JObject<'local>,
    enabled: jboolean,
) {
    unowned_env
        .with_env(|env| -> jni::errors::Result<()> {
            let event_loop: Result<MutexGuard<EventSender>, _> =
                unsafe { env.get_rust_field(&this, jni_str!("eventLoopHandle")) };
            match event_loop {
                Ok(event_loop) => event_loop.send(RuffleEvent::SetHoverClickMode(enabled)),
                Err(error) => {
                    log::warn!(
                        "Ignoring hover click mode change before event loop is ready: {error:?}"
                    );
                }
            }
            Ok(())
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}

#[no_mangle]
#[allow(clippy::missing_safety_doc)]
pub unsafe extern "C" fn Java_rs_ruffle_PlayerActivity_externalInterfaceCallback<'local>(
    mut unowned_env: EnvUnowned<'local>,
    this: JObject<'local>,
    name: JString<'local>,
    payload: JString<'local>,
) {
    unowned_env
        .with_env(|env| -> jni::errors::Result<()> {
            let callback_name = match name.try_to_string(env) {
                Ok(name) => name,
                Err(error) => {
                    log::warn!("Ignoring ExternalInterface callback with invalid name: {error}");
                    return Ok(());
                }
            };
            let payload = match payload.try_to_string(env) {
                Ok(payload) => payload,
                Err(error) => {
                    log::warn!("Ignoring ExternalInterface callback with invalid payload: {error}");
                    return Ok(());
                }
            };
            let event_loop: Result<MutexGuard<EventSender>, _> =
                unsafe { env.get_rust_field(&this, jni_str!("eventLoopHandle")) };
            match event_loop {
                Ok(event_loop) => event_loop.send(RuffleEvent::ExternalInterfaceCallback {
                    name: callback_name,
                    payload,
                }),
                Err(error) => {
                    log::warn!(
                        "Ignoring ExternalInterface callback before event loop is ready: {error:?}"
                    );
                }
            }
            Ok(())
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}

#[no_mangle]
#[allow(clippy::missing_safety_doc)]
pub unsafe extern "C" fn Java_rs_ruffle_PlayerActivity_nativeInit<'local>(
    mut unowned_env: EnvUnowned<'local>,
    class: JClass<'local>,
    crash_callback: JObject<'local>,
) {
    unowned_env
        .with_env(|env| -> jni::errors::Result<()> { native_init(env, &class, &crash_callback) })
        .resolve::<ThrowRuntimeExAndDefault>()
}

fn native_init(env: &mut Env, class: &JClass, crash_callback: &JObject) -> jni::errors::Result<()> {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("ruffle")
            .with_filter(
                android_logger::FilterBuilder::new()
                    .parse("warn,ruffle=info")
                    .build(),
            ),
    );

    let crash_callback = match env.new_global_ref(crash_callback) {
        Ok(callback) => callback,
        Err(error) => {
            log::error!("Failed to create crash callback global ref: {error}");
            JavaInterface::init(env, class);
            return Ok(());
        }
    };
    let jvm = match env.get_java_vm() {
        Ok(jvm) => jvm,
        Err(error) => {
            log::error!("Failed to get JavaVM for crash hook: {error}");
            JavaInterface::init(env, class);
            return Ok(());
        }
    };

    panic::set_hook(Box::new(move |info| {
        let backtrace = Backtrace::new();
        let thread = thread::current();
        let thread = thread.name().unwrap_or("<unnamed>");
        let message = match info.payload().downcast_ref::<&'static str>() {
            Some(s) => *s,
            None => match info.payload().downcast_ref::<String>() {
                Some(s) => &**s,
                None => "Box<Any>",
            },
        };

        let full = match info.location() {
            Some(location) => format!(
                "thread '{}' panicked at '{}': {}:{}\n{:?}",
                thread,
                message,
                location.file(),
                location.line(),
                backtrace
            ),
            None => format!(
                "thread '{}' panicked at '{}'\n{:?}",
                thread, message, backtrace
            ),
        };
        log::error!(target: "panic","{}", full);

        if SUPPRESS_PANIC_CALLBACK.with(Cell::get) {
            log::warn!("Suppressing crash callback for recoverable native panic");
            return;
        }

        // Any exception already pending on this thread is stashed by the attachment while the
        // callback runs, and re-thrown afterwards, so java will still discover it on their own.
        let result = jvm.attach_current_thread(|env| -> jni::errors::Result<()> {
            let java_message = env.new_string(full)?;
            env.call_method(
                &*crash_callback,
                jni_str!("onCrash"),
                jni_sig!("(Ljava/lang/String;)V"),
                &[(&java_message).into()],
            )?;
            Ok(())
        });
        if let Err(e) = result {
            log::error!(target: "panic", "Failed to report crash to java: {}", e);
        }
    }));

    JavaInterface::init(env, class);
    Ok(())
}

fn get_loc_in_window(app: &AndroidApp) -> (i32, i32) {
    // no worky :(
    //ndk_glue::native_activity().show_soft_input(true);

    match with_activity(app, JavaInterface::get_loc_in_window) {
        Ok(coords) => coords,
        Err(error) => {
            log::warn!("Failed to get input coordinates: {error}");
            (0, 0)
        }
    }
}

fn get_view_size(app: &AndroidApp) -> Result<(i32, i32), Box<dyn std::error::Error>> {
    let size = with_activity(app, |env, activity| {
        let width = JavaInterface::get_surface_width(env, activity);
        let height = JavaInterface::get_surface_height(env, activity);
        (width, height)
    })?;

    Ok(size)
}

#[no_mangle]
fn android_main(app: AndroidApp) {
    log::info!("Starting android_main...");
    // Must happen before any reqwest client is built (e.g. by the navigator backend).
    // We intentionally use `ring` instead of `aws-lc-rs` so Android builds do not require CMake.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    run(app);
}
