//! What the launcher needs from Android, through JNI (no Java code of our
//! own): the apps to show, their icons, and starting them.

use jni::objects::{JObject, JString, JValue};
use jni::JavaVM;
use winit::platform::android::activity::AndroidApp;

/// An app the launcher shows.
#[derive(Clone)]
pub struct App {
    pub package: String,
    pub activity: String,
    pub label: String,
}

/// An app's icon as RGBA pixels (not premultiplied), `size` × `size`.
pub struct Icon {
    pub size: usize,
    pub rgba: Vec<u8>,
}

/// Android's Java side, from the launcher's activity.
pub struct Android {
    vm: JavaVM,
    activity: JObject<'static>,
}

// The VM and the global reference to the activity may be used from any
// attached thread.
unsafe impl Send for Android {}
unsafe impl Sync for Android {}

type Result<T> = std::result::Result<T, String>;

fn err(e: jni::errors::Error) -> String {
    e.to_string()
}

impl Android {
    pub fn new(app: &AndroidApp) -> Result<Self> {
        // SAFETY: android-activity hands out the process's JavaVM and a global
        // reference to the activity that lives as long as the process.
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }.map_err(err)?;
        let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
        Ok(Self { vm, activity })
    }

    /// The apps with a launcher entry, sorted by name.
    pub fn apps(&self) -> Result<Vec<App>> {
        let mut env = self.vm.attach_current_thread().map_err(err)?;
        let result = (|| -> jni::errors::Result<Vec<App>> {
            let pm = env.call_method(&self.activity, "getPackageManager", "()Landroid/content/pm/PackageManager;", &[])?.l()?;
            let action = env.new_string("android.intent.action.MAIN")?;
            let intent = env.new_object("android/content/Intent", "(Ljava/lang/String;)V", &[JValue::Object(&action)])?;
            let category = env.new_string("android.intent.category.LAUNCHER")?;
            env.call_method(&intent, "addCategory", "(Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&category)])?;
            let list = env
                .call_method(&pm, "queryIntentActivities", "(Landroid/content/Intent;I)Ljava/util/List;", &[JValue::Object(&intent), JValue::Int(0)])?
                .l()?;
            let count = env.call_method(&list, "size", "()I", &[])?.i()?;
            let mut apps = Vec::new();
            for i in 0..count {
                let info = env.call_method(&list, "get", "(I)Ljava/lang/Object;", &[JValue::Int(i)])?.l()?;
                let activity_info = env.get_field(&info, "activityInfo", "Landroid/content/pm/ActivityInfo;")?.l()?;
                let package = env.get_field(&activity_info, "packageName", "Ljava/lang/String;")?.l()?;
                let name = env.get_field(&activity_info, "name", "Ljava/lang/String;")?.l()?;
                let label = env.call_method(&info, "loadLabel", "(Landroid/content/pm/PackageManager;)Ljava/lang/CharSequence;", &[JValue::Object(&pm)])?.l()?;
                let label = env.call_method(&label, "toString", "()Ljava/lang/String;", &[])?.l()?;
                let text = |env: &mut jni::JNIEnv, o: JObject| -> jni::errors::Result<String> { Ok(env.get_string(&JString::from(o))?.into()) };
                apps.push(App {
                    package: text(&mut env, package)?,
                    activity: text(&mut env, name)?,
                    label: text(&mut env, label)?,
                });
                env.delete_local_ref(info)?;
                env.delete_local_ref(activity_info)?;
            }
            Ok(apps)
        })();
        clear_exception(&mut env);
        let mut apps = result.map_err(err)?;
        apps.retain(|a| a.package != "com.nekoplayer.launcher");
        apps.sort_by_key(|a| a.label.to_lowercase());
        Ok(apps)
    }

    /// The icon of `app`, drawn at `size` pixels.
    pub fn icon(&self, app: &App, size: usize) -> Result<Icon> {
        let mut env = self.vm.attach_current_thread().map_err(err)?;
        let result = (|| -> jni::errors::Result<Icon> {
            let pm = env.call_method(&self.activity, "getPackageManager", "()Landroid/content/pm/PackageManager;", &[])?.l()?;
            let package = env.new_string(&app.package)?;
            let activity = env.new_string(&app.activity)?;
            let component = env.new_object(
                "android/content/ComponentName",
                "(Ljava/lang/String;Ljava/lang/String;)V",
                &[JValue::Object(&package), JValue::Object(&activity)],
            )?;
            let drawable = env
                .call_method(&pm, "getActivityIcon", "(Landroid/content/ComponentName;)Landroid/graphics/drawable/Drawable;", &[JValue::Object(&component)])?
                .l()?;
            let config = env.get_static_field("android/graphics/Bitmap$Config", "ARGB_8888", "Landroid/graphics/Bitmap$Config;")?.l()?;
            let n = size as i32;
            let bitmap = env
                .call_static_method(
                    "android/graphics/Bitmap",
                    "createBitmap",
                    "(IILandroid/graphics/Bitmap$Config;)Landroid/graphics/Bitmap;",
                    &[JValue::Int(n), JValue::Int(n), JValue::Object(&config)],
                )?
                .l()?;
            let canvas = env.new_object("android/graphics/Canvas", "(Landroid/graphics/Bitmap;)V", &[JValue::Object(&bitmap)])?;
            env.call_method(&drawable, "setBounds", "(IIII)V", &[JValue::Int(0), JValue::Int(0), JValue::Int(n), JValue::Int(n)])?;
            env.call_method(&drawable, "draw", "(Landroid/graphics/Canvas;)V", &[JValue::Object(&canvas)])?;
            let pixels = env.new_int_array(n * n)?;
            env.call_method(
                &bitmap,
                "getPixels",
                "([IIIIIII)V",
                &[JValue::Object(&pixels), JValue::Int(0), JValue::Int(n), JValue::Int(0), JValue::Int(0), JValue::Int(n), JValue::Int(n)],
            )?;
            let mut argb = vec![0i32; size * size];
            env.get_int_array_region(&pixels, 0, &mut argb)?;
            env.call_method(&bitmap, "recycle", "()V", &[])?;
            let rgba = argb
                .iter()
                .flat_map(|&p| {
                    let p = p as u32;
                    [(p >> 16) as u8, (p >> 8) as u8, p as u8, (p >> 24) as u8]
                })
                .collect();
            Ok(Icon { size, rgba })
        })();
        clear_exception(&mut env);
        result.map_err(err)
    }

    /// Starts `app` (a new task, or the one it already has).
    pub fn launch(&self, app: &App) -> Result<()> {
        let mut env = self.vm.attach_current_thread().map_err(err)?;
        let result = (|| -> jni::errors::Result<()> {
            let intent = env.new_object("android/content/Intent", "()V", &[])?;
            let package = env.new_string(&app.package)?;
            let activity = env.new_string(&app.activity)?;
            env.call_method(
                &intent,
                "setClassName",
                "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
                &[JValue::Object(&package), JValue::Object(&activity)],
            )?;
            let action = env.new_string("android.intent.action.MAIN")?;
            env.call_method(&intent, "setAction", "(Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&action)])?;
            let category = env.new_string("android.intent.category.LAUNCHER")?;
            env.call_method(&intent, "addCategory", "(Ljava/lang/String;)Landroid/content/Intent;", &[JValue::Object(&category)])?;
            // FLAG_ACTIVITY_NEW_TASK | FLAG_ACTIVITY_RESET_TASK_IF_NEEDED
            env.call_method(&intent, "addFlags", "(I)Landroid/content/Intent;", &[JValue::Int(0x1020_0000)])?;
            env.call_method(&self.activity, "startActivity", "(Landroid/content/Intent;)V", &[JValue::Object(&intent)])?;
            Ok(())
        })();
        clear_exception(&mut env);
        result.map_err(err)
    }

    /// Opens Android's app info page of `app` (uninstall, storage, rights).
    pub fn app_info(&self, app: &App) -> Result<()> {
        let mut env = self.vm.attach_current_thread().map_err(err)?;
        let result = (|| -> jni::errors::Result<()> {
            let action = env.new_string("android.settings.APPLICATION_DETAILS_SETTINGS")?;
            let uri_text = env.new_string(format!("package:{}", app.package))?;
            let uri = env.call_static_method("android/net/Uri", "parse", "(Ljava/lang/String;)Landroid/net/Uri;", &[JValue::Object(&uri_text)])?.l()?;
            let intent = env.new_object("android/content/Intent", "(Ljava/lang/String;Landroid/net/Uri;)V", &[JValue::Object(&action), JValue::Object(&uri)])?;
            env.call_method(&intent, "addFlags", "(I)Landroid/content/Intent;", &[JValue::Int(0x1000_0000)])?;
            env.call_method(&self.activity, "startActivity", "(Landroid/content/Intent;)V", &[JValue::Object(&intent)])?;
            Ok(())
        })();
        clear_exception(&mut env);
        result.map_err(err)
    }

    /// Opens Android's wallpaper choice (pictures, live wallpapers, styles).
    pub fn choose_wallpaper(&self, title: &str) -> Result<()> {
        let mut env = self.vm.attach_current_thread().map_err(err)?;
        let result = (|| -> jni::errors::Result<()> {
            let action = env.new_string("android.intent.action.SET_WALLPAPER")?;
            let intent = env.new_object("android/content/Intent", "(Ljava/lang/String;)V", &[JValue::Object(&action)])?;
            let title = env.new_string(title)?;
            let chooser = env
                .call_static_method(
                    "android/content/Intent",
                    "createChooser",
                    "(Landroid/content/Intent;Ljava/lang/CharSequence;)Landroid/content/Intent;",
                    &[JValue::Object(&intent), JValue::Object(&title)],
                )?
                .l()?;
            env.call_method(&self.activity, "startActivity", "(Landroid/content/Intent;)V", &[JValue::Object(&chooser)])?;
            Ok(())
        })();
        clear_exception(&mut env);
        result.map_err(err)
    }

    /// Lets Android's wallpaper show through the window. NativeActivity makes
    /// its window opaque (RGB_565) when it starts; its native side can change
    /// that from any thread. Returns whether it worked.
    pub fn show_wallpaper(&self) -> bool {
        unsafe extern "C" {
            fn ANativeActivity_setWindowFormat(activity: *mut std::ffi::c_void, format: i32);
        }
        const WINDOW_FORMAT_RGBA_8888: i32 = 1;
        let Ok(mut env) = self.vm.attach_current_thread() else { return false };
        // NativeActivity keeps its native side (an ANativeActivity) in
        // mNativeHandle, but only once loading the native code has returned:
        // this code already runs then, so it waits for the field (up to 3 s).
        for _ in 0..60 {
            let handle = env.get_field(&self.activity, "mNativeHandle", "J").and_then(|v| v.j());
            clear_exception(&mut env);
            match handle {
                Ok(ptr) if ptr != 0 => {
                    unsafe { ANativeActivity_setWindowFormat(ptr as *mut std::ffi::c_void, WINDOW_FORMAT_RGBA_8888) };
                    return true;
                }
                Ok(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
                Err(_) => return false,
            }
        }
        false
    }

    /// The text on Android's clipboard, if there is any (an app may read it
    /// while it is in front; Android then says so in a toast).
    pub fn clipboard_text(&self) -> Option<String> {
        let mut env = self.vm.attach_current_thread().ok()?;
        let result = (|| -> jni::errors::Result<Option<String>> {
            let name = env.new_string("clipboard")?;
            let manager = env
                .call_method(&self.activity, "getSystemService", "(Ljava/lang/String;)Ljava/lang/Object;", &[JValue::Object(&name)])?
                .l()?;
            if manager.is_null() {
                return Ok(None);
            }
            let clip = env.call_method(&manager, "getPrimaryClip", "()Landroid/content/ClipData;", &[])?.l()?;
            if clip.is_null() || env.call_method(&clip, "getItemCount", "()I", &[])?.i()? < 1 {
                return Ok(None);
            }
            let item = env.call_method(&clip, "getItemAt", "(I)Landroid/content/ClipData$Item;", &[JValue::Int(0)])?.l()?;
            let text = env
                .call_method(&item, "coerceToText", "(Landroid/content/Context;)Ljava/lang/CharSequence;", &[JValue::Object(&self.activity)])?
                .l()?;
            if text.is_null() {
                return Ok(None);
            }
            let text = env.call_method(&text, "toString", "()Ljava/lang/String;", &[])?.l()?;
            Ok(Some(env.get_string(&JString::from(text))?.into()))
        })();
        clear_exception(&mut env);
        result.ok().flatten()
    }

    /// Android's language ("de", "en", ...).
    pub fn language(&self) -> String {
        let Ok(mut env) = self.vm.attach_current_thread() else { return "en".into() };
        let result = (|| -> jni::errors::Result<String> {
            let locale = env.call_static_method("java/util/Locale", "getDefault", "()Ljava/util/Locale;", &[])?.l()?;
            let language = env.call_method(&locale, "getLanguage", "()Ljava/lang/String;", &[])?.l()?;
            Ok(env.get_string(&JString::from(language))?.into())
        })();
        clear_exception(&mut env);
        result.unwrap_or_else(|_| "en".into())
    }
}

/// A Java exception must not stay pending, or the next JNI call aborts.
fn clear_exception(env: &mut jni::JNIEnv) {
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_describe();
        let _ = env.exception_clear();
    }
}
