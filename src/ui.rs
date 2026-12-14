use ruffle_core::backend::navigator::OwnedFuture;
use ruffle_core::backend::ui::{
    DialogLoaderError, DialogResultFuture, FileDialogResult, FileFilter, FontDefinition,
    FullscreenError, LanguageIdentifier, MouseCursor, MultiDialogResultFuture,
    MultiFileDialogResult, UiBackend, US_ENGLISH,
};
use ruffle_core::font::{FontAtlases, FontFileData, FontMetrics, FontQuery, FontRenderer, Glyph};
use ruffle_core::swf::Twips;
use ruffle_render::bitmap::{Bitmap, BitmapFormat};
use std::cell::RefCell;
use std::convert::TryInto;
use std::sync::{Arc, OnceLock};
use url::Url;

use crate::java::JavaInterface;
use crate::with_current_activity;
use jni::objects::{
    JByteArray, JClass, JIntArray, JObject, JStaticMethodID, JString, JValue, ReleaseMode,
};
use jni::refs::Global;
use jni::signature::ReturnType;
use jni::{jni_sig, jni_str, Env};

#[derive(Clone)]
struct AndroidFontSource {
    data: Arc<dyn AsRef<[u8]>>,
    index: u32,
}

struct AndroidFontRendererJni {
    class: Global<JClass<'static>>,
    metrics: JStaticMethodID,
    render_glyph: JStaticMethodID,
}

static ANDROID_FONT_RENDERER_JNI: OnceLock<AndroidFontRendererJni> = OnceLock::new();

pub struct AndroidUiBackend {
    font_source: RefCell<Option<Option<AndroidFontSource>>>,
    atlases: FontAtlases,
}

impl AndroidUiBackend {
    pub fn new() -> Self {
        Self {
            font_source: RefCell::new(None),
            atlases: FontAtlases::new(),
        }
    }

    fn font_source(&self) -> Option<AndroidFontSource> {
        if let Some(cached) = self.font_source.borrow().as_ref() {
            return cached.clone();
        }

        let source = load_android_font_source();
        *self.font_source.borrow_mut() = Some(source.clone());
        source
    }
}

impl UiBackend for AndroidUiBackend {
    fn mouse_visible(&self) -> bool {
        false
    }

    fn set_mouse_visible(&mut self, _visible: bool) {}

    fn set_mouse_cursor(&mut self, _cursor: MouseCursor) {}

    fn clipboard_content(&mut self) -> String {
        String::new()
    }

    fn set_clipboard_content(&mut self, _content: String) {}

    fn set_fullscreen(&mut self, _is_full: bool) -> Result<(), FullscreenError> {
        Ok(())
    }

    fn display_root_movie_download_failed_message(&self, invalid_swf: bool, fetched_error: String) {
        let reason = if invalid_swf {
            "\u{4e0d}\u{662f}\u{6709}\u{6548}\u{7684} SWF \u{6587}\u{4ef6}"
        } else if fetched_error.to_lowercase().contains("domain") {
            "\u{57df}\u{540d}\u{89e3}\u{6790}\u{5931}\u{8d25}\u{ff0c}\u{8bf7}\u{68c0}\u{67e5}\u{624b}\u{673a}\u{7f51}\u{7edc}/DNS \u{6216}\u{66f4}\u{6362}\u{53ef}\u{8bbf}\u{95ee}\u{7684}\u{94fe}\u{63a5}"
        } else {
            "\u{4e0b}\u{8f7d}\u{5931}\u{8d25}"
        };
        let message =
            format!("\u{52a0}\u{8f7d} SWF \u{5931}\u{8d25}\u{ff1a}{reason}\n{fetched_error}");
        with_android_activity(|env, activity| {
            JavaInterface::show_load_error(env, activity, &message);
        });
    }

    fn message(&self, _message: &str) {}

    fn open_virtual_keyboard(&self) {
        with_android_activity(|env, activity| {
            JavaInterface::show_virtual_keyboard(env, activity);
        });
    }

    fn close_virtual_keyboard(&self) {
        with_android_activity(|env, activity| {
            JavaInterface::hide_virtual_keyboard(env, activity);
        });
    }

    fn language(&self) -> LanguageIdentifier {
        US_ENGLISH.clone()
    }

    fn display_unsupported_video(&self, _url: Url) {}

    fn load_device_font(&self, query: &FontQuery, register: &mut dyn FnMut(FontDefinition)) {
        if let Some(font_renderer) = AndroidCanvasFontRenderer::new(
            normalize_android_font_family(&query.name),
            query.is_bold,
            query.is_italic,
            &self.atlases,
        ) {
            register(FontDefinition::ExternalRenderer {
                name: query.name.clone(),
                is_bold: query.is_bold,
                is_italic: query.is_italic,
                font_renderer: Box::new(font_renderer),
            });
            return;
        }

        if let Some(source) = self.font_source() {
            register(FontDefinition::FontFile {
                name: query.name.clone(),
                is_bold: query.is_bold,
                is_italic: query.is_italic,
                data: FontFileData::new_shared(source.data),
                index: source.index,
            });
        }
    }

    fn sort_device_fonts(
        &self,
        query: &FontQuery,
        register: &mut dyn FnMut(FontDefinition),
    ) -> Vec<FontQuery> {
        self.load_device_font(query, register);
        vec![query.clone()]
    }

    fn display_file_open_dialog(
        &mut self,
        _filters: Vec<FileFilter>,
    ) -> Option<DialogResultFuture> {
        Some(canceled_file_dialog())
    }

    fn display_file_open_dialog_multiple(
        &mut self,
        _filters: Vec<FileFilter>,
    ) -> Option<MultiDialogResultFuture> {
        Some(Box::pin(async move { Ok(MultiFileDialogResult::Canceled) }))
    }

    fn display_file_save_dialog(
        &mut self,
        _file_name: String,
        _title: String,
    ) -> Option<DialogResultFuture> {
        Some(canceled_file_dialog())
    }

    fn close_file_dialog(&mut self) {}
}

fn with_android_activity(f: impl FnOnce(&mut Env, &JObject)) {
    if let Err(err) = with_current_activity(f) {
        log::error!("Failed to access Android activity: {}", err);
    }
}

fn canceled_file_dialog() -> OwnedFuture<FileDialogResult, DialogLoaderError> {
    Box::pin(async move { Ok(FileDialogResult::Canceled) })
}

fn load_android_font_source() -> Option<AndroidFontSource> {
    const FONT_PATHS: &[(&str, u32)] = &[
        ("/system/fonts/NotoSansCJK-Regular.ttc", 2),
        ("/system/fonts/NotoSansSC-Regular.otf", 0),
        ("/system/fonts/DroidSansFallback.ttf", 0),
        ("/system/fonts/MiSansVF.ttf", 0),
        ("/product/fonts/MiSansVF.ttf", 0),
        ("/system/fonts/Roboto-Regular.ttf", 0),
    ];

    for (path, index) in FONT_PATHS {
        match std::fs::read(path) {
            Ok(data) => {
                log::info!("Loaded Android device font source: {path}#{index}");
                return Some(AndroidFontSource {
                    data: Arc::new(data),
                    index: *index,
                });
            }
            Err(err) => {
                log::debug!("Android device font source unavailable: {path}: {err}");
            }
        }
    }

    log::warn!("No Android device font source found");
    None
}

fn normalize_android_font_family(family: &str) -> String {
    match family.to_ascii_lowercase().as_str() {
        "android cjk" | "arial" | "simsun" | "_sans" => "sans-serif".to_string(),
        "_serif" => "serif".to_string(),
        "_typewriter" => "monospace".to_string(),
        _ if family == "宋体" => "sans-serif".to_string(),
        _ => family.to_string(),
    }
}

struct RenderedAndroidGlyph {
    width: u32,
    height: u32,
    advance: i32,
    tx: i32,
    has_native_color: bool,
    pixels: Vec<u8>,
}

#[derive(Debug)]
struct AndroidCanvasFontRenderer {
    family: String,
    is_bold: bool,
    is_italic: bool,
    metrics: FontMetrics,
    atlases: FontAtlases,
}

impl AndroidCanvasFontRenderer {
    const SCALE: f32 = 64.0 * 20.0;
    const GLYPH_HEADER_BYTES: usize = 20;

    fn new(family: String, is_bold: bool, is_italic: bool, atlases: &FontAtlases) -> Option<Self> {
        let metrics = android_font_metrics(&family, is_bold, is_italic)?;

        Some(Self {
            family,
            is_bold,
            is_italic,
            metrics,
            atlases: atlases.clone(),
        })
    }
}

impl FontRenderer for AndroidCanvasFontRenderer {
    fn scale(&self) -> f32 {
        Self::SCALE
    }

    fn get_font_metrics(&self) -> FontMetrics {
        self.metrics
    }

    fn has_kerning_info(&self) -> bool {
        false
    }

    fn render_glyph(&self, character: char) -> Option<Glyph> {
        let rendered = android_render_glyph(&self.family, self.is_bold, self.is_italic, character)?;
        let bitmap = Bitmap::new(
            rendered.width,
            rendered.height,
            BitmapFormat::Rgba,
            rendered.pixels,
        );
        let atlas_glyph =
            self.atlases
                .rgba()
                .new_glyph(bitmap, Twips::new(rendered.tx), Twips::ZERO);
        Some(Glyph::from_atlas_with_native_color(
            character,
            atlas_glyph,
            Twips::new(rendered.advance),
            rendered.has_native_color,
        ))
    }

    fn calculate_kerning(&self, _left: char, _right: char) -> Twips {
        Twips::ZERO
    }

    fn atlases(&self) -> Option<&FontAtlases> {
        Some(&self.atlases)
    }
}

fn read_i32_le(bytes: &[u8], offset: usize) -> Option<i32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(i32::from_le_bytes(slice.try_into().ok()?))
}

fn with_android_font_renderer<R>(
    family: &str,
    is_bold: bool,
    is_italic: bool,
    f: impl FnOnce(&mut Env, &AndroidFontRendererJni, &JString, bool, bool) -> Option<R>,
) -> Option<R> {
    with_current_activity(|env, activity| {
        let jni = android_font_renderer_jni(env, activity)?;
        let family = env.new_string(family).ok()?;
        f(env, jni, &family, is_bold, is_italic)
    })
    .ok()
    .flatten()
}

fn android_font_renderer_jni(
    env: &mut Env<'_>,
    activity: &JObject<'_>,
) -> Option<&'static AndroidFontRendererJni> {
    if let Some(cached) = ANDROID_FONT_RENDERER_JNI.get() {
        return Some(cached);
    }

    let class = load_android_font_renderer_class(env, activity)?;
    let metrics = env
        .get_static_method_id(
            &class,
            jni_str!("metrics"),
            jni_sig!("(Ljava/lang/String;ZZ)[I"),
        )
        .map_err(|error| {
            clear_pending_jni_exception(env, "resolving AndroidFontRenderer.metrics");
            log::warn!("Failed to resolve AndroidFontRenderer.metrics: {error}");
        })
        .ok()?;
    let render_glyph = env
        .get_static_method_id(
            &class,
            jni_str!("renderGlyph"),
            jni_sig!("(Ljava/lang/String;ZZI)[B"),
        )
        .map_err(|error| {
            clear_pending_jni_exception(env, "resolving AndroidFontRenderer.renderGlyph");
            log::warn!("Failed to resolve AndroidFontRenderer.renderGlyph: {error}");
        })
        .ok()?;
    let global_class = env
        .new_global_ref(class)
        .map_err(|error| {
            clear_pending_jni_exception(env, "caching AndroidFontRenderer global ref");
            log::warn!("Failed to cache AndroidFontRenderer class: {error}");
        })
        .ok()?;

    let _ = ANDROID_FONT_RENDERER_JNI.set(AndroidFontRendererJni {
        class: global_class,
        metrics,
        render_glyph,
    });
    ANDROID_FONT_RENDERER_JNI.get()
}

fn load_android_font_renderer_class<'local>(
    env: &mut Env<'local>,
    activity: &JObject<'_>,
) -> Option<JClass<'local>> {
    let class_loader = match env.call_method(
        activity,
        jni_str!("getClassLoader"),
        jni_sig!("()Ljava/lang/ClassLoader;"),
        &[],
    ) {
        Ok(value) => value.l().ok()?,
        Err(error) => {
            clear_pending_jni_exception(env, "getting Android class loader");
            log::warn!("Failed to get Android class loader: {error}");
            return None;
        }
    };
    let class_name = env.new_string("rs.ruffle.AndroidFontRenderer").ok()?;
    match env.call_method(
        &class_loader,
        jni_str!("loadClass"),
        jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"),
        &[JValue::Object(class_name.as_ref())],
    ) {
        Ok(value) => value
            .l()
            .ok()
            .map(|obj| unsafe { JClass::from_raw(env, obj.into_raw()) }),
        Err(error) => {
            clear_pending_jni_exception(env, "loading Android font renderer class");
            log::warn!("Failed to load Android font renderer class: {error}");
            None
        }
    }
}

fn clear_pending_jni_exception(env: &mut Env<'_>, context: &str) {
    if env.exception_check() {
        env.exception_clear();
        log::warn!("Cleared Java exception while {context}");
    }
}

fn android_font_metrics(family: &str, is_bold: bool, is_italic: bool) -> Option<FontMetrics> {
    with_android_font_renderer(
        family,
        is_bold,
        is_italic,
        |env, jni, family, is_bold, is_italic| {
            let result = unsafe {
                env.call_static_method_unchecked(
                    &*jni.class,
                    jni.metrics,
                    ReturnType::Array,
                    &[
                        JValue::Object(family.as_ref()).as_jni(),
                        JValue::Bool(is_bold).as_jni(),
                        JValue::Bool(is_italic).as_jni(),
                    ],
                )
            }
            .map_err(|error| {
                clear_pending_jni_exception(env, "calling Android font metrics");
                log::warn!("Failed to call Android font metrics: {error}");
            })
            .ok()?
            .l()
            .ok()?;
            if result.is_null() {
                return None;
            }
            let metrics = unsafe { JIntArray::from_raw(env, result.into_raw()) };
            let elements = unsafe { metrics.get_elements(env, ReleaseMode::NoCopyBack).ok()? };
            let data = unsafe { std::slice::from_raw_parts(elements.as_ptr(), elements.len()) };
            if data.len() < 3 {
                return None;
            }
            Some(FontMetrics {
                scale: AndroidCanvasFontRenderer::SCALE,
                ascent: data[0],
                descent: data[1],
                leading: data[2] as i16,
            })
        },
    )
}

fn android_render_glyph(
    family: &str,
    is_bold: bool,
    is_italic: bool,
    character: char,
) -> Option<RenderedAndroidGlyph> {
    with_android_font_renderer(
        family,
        is_bold,
        is_italic,
        |env, jni, family, is_bold, is_italic| {
            let codepoint = character as i32;
            let result = unsafe {
                env.call_static_method_unchecked(
                    &*jni.class,
                    jni.render_glyph,
                    ReturnType::Array,
                    &[
                        JValue::Object(family.as_ref()).as_jni(),
                        JValue::Bool(is_bold).as_jni(),
                        JValue::Bool(is_italic).as_jni(),
                        JValue::Int(codepoint).as_jni(),
                    ],
                )
            }
            .map_err(|error| {
                clear_pending_jni_exception(env, "calling Android glyph renderer");
                log::warn!("Failed to call Android glyph renderer: {error}");
            })
            .ok()?
            .l()
            .ok()?;
            if result.is_null() {
                return None;
            }
            let bytes = unsafe { JByteArray::from_raw(env, result.into_raw()) };
            let elements = unsafe { bytes.get_elements(env, ReleaseMode::NoCopyBack).ok()? };
            let data = unsafe {
                std::slice::from_raw_parts(elements.as_ptr() as *const u8, elements.len())
            };
            if data.len() < AndroidCanvasFontRenderer::GLYPH_HEADER_BYTES {
                log::warn!("Android glyph renderer returned a truncated glyph");
                return None;
            }

            let width = read_i32_le(data, 0)?;
            let height = read_i32_le(data, 4)?;
            let advance = read_i32_le(data, 8)?;
            let tx = read_i32_le(data, 12)?;
            let has_native_color = read_i32_le(data, 16)? != 0;
            if width <= 0 || height <= 0 {
                return None;
            }

            let width = width as u32;
            let height = height as u32;
            let expected_len = AndroidCanvasFontRenderer::GLYPH_HEADER_BYTES
                .checked_add(width as usize * height as usize * 4)?;
            if data.len() != expected_len {
                log::warn!(
                    "Android glyph renderer returned {} bytes, expected {expected_len}",
                    data.len()
                );
                return None;
            }

            Some(RenderedAndroidGlyph {
                width,
                height,
                advance,
                tx,
                has_native_color,
                pixels: data[AndroidCanvasFontRenderer::GLYPH_HEADER_BYTES..].to_vec(),
            })
        },
    )
}
