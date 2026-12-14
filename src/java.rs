use jni::objects::{
    JClass, JIntArray, JMethodID, JObject, JObjectArray, JString, JValue, ReleaseMode,
};
use jni::signature::{Primitive, ReturnType};
use jni::{jni_sig, jni_str, Env};
use ruffle_core::ContextMenuItem;
use std::path::PathBuf;
use std::sync::OnceLock;

/// Handles to various items on the Java `PlayerActivity` class.
/// This is statically initialized once at startup, via the Java method `nativeInit()`.
/// This avoids needing to pay the lookup and validation penalty for every single call back into Java,
/// which can be a significant cost.
pub struct JavaInterface {
    get_surface_width: JMethodID,
    get_surface_height: JMethodID,
    show_context_menu: JMethodID,
    get_trace_output: JMethodID,
    get_swf_uri: JMethodID,
    get_loc_in_window: JMethodID,
    get_android_data_storage_dir: JMethodID,
    get_android_app_data_dir: JMethodID,
    show_virtual_keyboard: JMethodID,
    hide_virtual_keyboard: JMethodID,
    update_server_metrics: JMethodID,
    update_fps: JMethodID,
}

static JAVA_INTERFACE: OnceLock<JavaInterface> = OnceLock::new();

impl JavaInterface {
    pub fn get_surface_width(env: &mut Env, this: &JObject) -> i32 {
        let result = unsafe {
            env.call_method_unchecked(
                this,
                Self::get().get_surface_width,
                ReturnType::Primitive(Primitive::Int),
                &[],
            )
        };
        result
            .expect("getSurfaceWidth() must never throw")
            .i()
            .unwrap()
    }

    pub fn get_surface_height(env: &mut Env, this: &JObject) -> i32 {
        let result = unsafe {
            env.call_method_unchecked(
                this,
                Self::get().get_surface_height,
                ReturnType::Primitive(Primitive::Int),
                &[],
            )
        };
        result
            .expect("getSurfaceHeight() must never throw")
            .i()
            .unwrap()
    }

    pub fn show_context_menu(env: &mut Env, this: &JObject, items: &[ContextMenuItem]) {
        let arr = JObjectArray::<JString>::new(env, items.len(), JString::null()).unwrap();
        for (i, e) in items.iter().enumerate() {
            let s = env
                .new_string(format!(
                    "{} {} {} {}",
                    e.enabled, e.separator_before, e.checked, e.caption
                ))
                .unwrap();
            arr.set_element(env, i, &s).unwrap();
        }
        let result = unsafe {
            env.call_method_unchecked(
                this,
                Self::get().show_context_menu,
                ReturnType::Primitive(Primitive::Void),
                &[JValue::Object(arr.as_ref()).as_jni()],
            )
        };
        result.expect("showContextMenu() must never throw");
    }

    pub fn get_trace_output(env: &mut Env, this: &JObject) -> Option<PathBuf> {
        let result = unsafe {
            env.call_method_unchecked(this, Self::get().get_trace_output, ReturnType::Object, &[])
        };
        let object = result
            .expect("getTraceOutput() must never throw")
            .l()
            .unwrap();
        if object.is_null() {
            return None;
        }
        let string_object = unsafe { env.as_cast_unchecked::<JString>(&object) };
        let url = string_object.try_to_string(env).unwrap();
        Some(url.into())
    }

    pub fn get_swf_uri(env: &mut Env, this: &JObject) -> Option<String> {
        let result = unsafe {
            env.call_method_unchecked(this, Self::get().get_swf_uri, ReturnType::Object, &[])
        };
        let object = result.expect("getSwfUri() must never throw").l().unwrap();
        if object.is_null() {
            return None;
        }
        let string_object = unsafe { env.as_cast_unchecked::<JString>(&object) };
        let url = string_object.try_to_string(env).unwrap();
        Some(url)
    }

    pub fn get_loc_in_window(env: &mut Env, this: &JObject) -> (i32, i32) {
        let result = unsafe {
            env.call_method_unchecked(this, Self::get().get_loc_in_window, ReturnType::Array, &[])
        };
        let object = result
            .expect("getLocInWindow() must never throw")
            .l()
            .unwrap();
        let arr = unsafe { JIntArray::from_raw(env, object.into_raw()) };
        let elements = unsafe { arr.get_elements(env, ReleaseMode::NoCopyBack).unwrap() };
        let data = unsafe { std::slice::from_raw_parts(elements.as_ptr(), elements.len()) };
        (data[0], data[1])
    }

    pub fn get_android_data_storage_dir(env: &mut Env, this: &JObject) -> PathBuf {
        let result = unsafe {
            env.call_method_unchecked(
                this,
                Self::get().get_android_data_storage_dir,
                ReturnType::Object,
                &[],
            )
        };
        let object = result
            .expect("getAndroidDataStorageDir() must never throw")
            .l()
            .unwrap();
        let string_object = unsafe { env.as_cast_unchecked::<JString>(&object) };
        let path = string_object.try_to_string(env).unwrap();
        PathBuf::from(path)
    }

    pub fn get_android_app_data_dir(env: &mut Env, this: &JObject) -> PathBuf {
        let result = unsafe {
            env.call_method_unchecked(
                this,
                Self::get().get_android_app_data_dir,
                ReturnType::Object,
                &[],
            )
        };
        let object = result
            .expect("getAndroidAppDataDir() must never throw")
            .l()
            .unwrap();
        let string_object = unsafe { env.as_cast_unchecked::<JString>(&object) };
        let path = string_object.try_to_string(env).unwrap();
        PathBuf::from(path)
    }

    pub fn get_render_backend(env: &mut Env, this: &JObject) -> String {
        let result = env.call_method(
            this,
            jni_str!("getRenderBackend"),
            jni_sig!("()Ljava/lang/String;"),
            &[],
        );
        let object = result
            .expect("getRenderBackend() must never throw")
            .l()
            .unwrap();
        let string_object = unsafe { env.as_cast_unchecked::<JString>(&object) };
        string_object.try_to_string(env).unwrap()
    }

    pub fn get_render_scale(env: &mut Env, this: &JObject) -> f32 {
        env.call_method(this, jni_str!("getRenderScale"), jni_sig!("()F"), &[])
            .expect("getRenderScale() must never throw")
            .f()
            .unwrap_or(1.0)
    }

    pub fn show_load_failure(env: &mut Env, this: &JObject, message: &str) {
        let java_message = env.new_string(message).unwrap();
        let result = env.call_method(
            this,
            jni_str!("showLoadFailureAndExit"),
            jni_sig!("(Ljava/lang/String;)V"),
            &[(&java_message).into()],
        );
        result.expect("showLoadFailureAndExit() must never throw");
    }

    pub fn show_load_error(env: &mut Env, this: &JObject, message: &str) {
        let java_message = env.new_string(message).unwrap();
        let result = env.call_method(
            this,
            jni_str!("showLoadFailure"),
            jni_sig!("(Ljava/lang/String;)V"),
            &[(&java_message).into()],
        );
        result.expect("showLoadFailure() must never throw");
    }

    pub fn show_web_renderer(env: &mut Env, this: &JObject, movie_url: &str) {
        let java_url = env.new_string(movie_url).unwrap();
        let result = env.call_method(
            this,
            jni_str!("showWebRenderer"),
            jni_sig!("(Ljava/lang/String;)V"),
            &[(&java_url).into()],
        );
        result.expect("showWebRenderer() must never throw");
    }

    pub fn open_web_login(env: &mut Env, this: &JObject, url: &str) {
        let java_url = env.new_string(url).unwrap();
        let result = env.call_method(
            this,
            jni_str!("openWebLogin"),
            jni_sig!("(Ljava/lang/String;)V"),
            &[(&java_url).into()],
        );
        result.expect("openWebLogin() must never throw");
    }

    pub fn handle_external_interface_call(
        env: &mut Env,
        this: &JObject,
        name: &str,
        args: &str,
        url: Option<&str>,
    ) {
        let java_name = env.new_string(name).unwrap();
        let java_args = env.new_string(args).unwrap();
        let java_url = url.map(|url| env.new_string(url).unwrap());
        let null_url = JObject::null();
        let url_value = match java_url.as_ref() {
            Some(url) => JValue::Object(url.as_ref()),
            None => JValue::Object(&null_url),
        };
        let result = env.call_method(
            this,
            jni_str!("handleExternalInterfaceCall"),
            jni_sig!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V"),
            &[(&java_name).into(), (&java_args).into(), url_value],
        );
        result.expect("handleExternalInterfaceCall() must never throw");
    }

    pub fn show_virtual_keyboard(env: &mut Env, this: &JObject) {
        let result = unsafe {
            env.call_method_unchecked(
                this,
                Self::get().show_virtual_keyboard,
                ReturnType::Primitive(Primitive::Void),
                &[],
            )
        };
        result.expect("showVirtualKeyboard() must never throw");
    }

    pub fn hide_virtual_keyboard(env: &mut Env, this: &JObject) {
        let result = unsafe {
            env.call_method_unchecked(
                this,
                Self::get().hide_virtual_keyboard,
                ReturnType::Primitive(Primitive::Void),
                &[],
            )
        };
        result.expect("hideVirtualKeyboard() must never throw");
    }

    pub fn update_server_metrics(env: &mut Env, this: &JObject, text: &str) {
        let java_text = env.new_string(text).unwrap();
        let result = unsafe {
            env.call_method_unchecked(
                this,
                Self::get().update_server_metrics,
                ReturnType::Primitive(Primitive::Void),
                &[JValue::Object(java_text.as_ref()).as_jni()],
            )
        };
        result.expect("updateServerMetrics() must never throw");
    }

    pub fn update_fps(env: &mut Env, this: &JObject, text: &str) {
        let java_text = env.new_string(text).unwrap();
        let result = unsafe {
            env.call_method_unchecked(
                this,
                Self::get().update_fps,
                ReturnType::Primitive(Primitive::Void),
                &[JValue::Object(java_text.as_ref()).as_jni()],
            )
        };
        result.expect("updateFps() must never throw");
    }

    pub fn get() -> &'static JavaInterface {
        JAVA_INTERFACE
            .get()
            .expect("Java interface must have been created via nativeInit()")
    }

    pub fn init(env: &mut Env, class: &JClass) {
        let _ = JAVA_INTERFACE.set(JavaInterface {
            get_surface_width: env
                .get_method_id(class, jni_str!("getSurfaceWidth"), jni_sig!("()I"))
                .expect("getSurfaceWidth must exist"),
            get_surface_height: env
                .get_method_id(class, jni_str!("getSurfaceHeight"), jni_sig!("()I"))
                .expect("getSurfaceHeight must exist"),
            show_context_menu: env
                .get_method_id(
                    class,
                    jni_str!("showContextMenu"),
                    jni_sig!("([Ljava/lang/String;)V"),
                )
                .expect("showContextMenu must exist"),
            get_trace_output: env
                .get_method_id(
                    class,
                    jni_str!("getTraceOutput"),
                    jni_sig!("()Ljava/lang/String;"),
                )
                .expect("getTraceOutput must exist"),
            get_swf_uri: env
                .get_method_id(
                    class,
                    jni_str!("getSwfUri"),
                    jni_sig!("()Ljava/lang/String;"),
                )
                .expect("getSwfUri must exist"),
            get_loc_in_window: env
                .get_method_id(class, jni_str!("getLocInWindow"), jni_sig!("()[I"))
                .expect("getLocInWindow must exist"),
            get_android_data_storage_dir: env
                .get_method_id(
                    class,
                    jni_str!("getAndroidDataStorageDir"),
                    jni_sig!("()Ljava/lang/String;"),
                )
                .expect("getAndroidDataStorageDir must exist"),
            get_android_app_data_dir: env
                .get_method_id(
                    class,
                    jni_str!("getAndroidAppDataDir"),
                    jni_sig!("()Ljava/lang/String;"),
                )
                .expect("getAndroidAppDataDir must exist"),
            show_virtual_keyboard: env
                .get_method_id(class, jni_str!("showVirtualKeyboard"), jni_sig!("()V"))
                .expect("showVirtualKeyboard must exist"),
            hide_virtual_keyboard: env
                .get_method_id(class, jni_str!("hideVirtualKeyboard"), jni_sig!("()V"))
                .expect("hideVirtualKeyboard must exist"),
            update_server_metrics: env
                .get_method_id(
                    class,
                    jni_str!("updateServerMetrics"),
                    jni_sig!("(Ljava/lang/String;)V"),
                )
                .expect("updateServerMetrics must exist"),
            update_fps: env
                .get_method_id(
                    class,
                    jni_str!("updateFps"),
                    jni_sig!("(Ljava/lang/String;)V"),
                )
                .expect("updateFps must exist"),
        });
    }
}
