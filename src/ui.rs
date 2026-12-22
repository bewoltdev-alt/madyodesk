use std::{
    collections::HashMap,
    iter::FromIterator,
    sync::{Arc, Mutex},
};

use sciter::Value;

use hbb_common::{
    allow_err,
    config::{LocalConfig, PeerConfig},
    log,
};

#[cfg(not(feature = "flutter"))]
use crate::ui_session_interface::Session;
use crate::{common::get_app_name, ipc, ui_interface::*};

mod cm;
#[cfg(feature = "inline")]
pub mod inline;
pub mod remote;

#[allow(dead_code)]
type Status = (i32, bool, i64, String);

lazy_static::lazy_static! {
    // stupid workaround for https://sciter.com/forums/topic/crash-on-latest-tis-mac-sdk-sometimes/
    static ref STUPID_VALUES: Mutex<Vec<Arc<Vec<Value>>>> = Default::default();
}

#[cfg(not(feature = "flutter"))]
lazy_static::lazy_static! {
    pub static ref CUR_SESSION: Arc<Mutex<Option<Session<remote::SciterHandler>>>> = Default::default();
}

struct UIHostHandler;

pub fn start(args: &mut [String]) {
    #[cfg(target_os = "macos")]
    crate::platform::delegate::show_dock();
    #[cfg(all(target_os = "linux", feature = "inline"))]
    {
        let app_dir = std::env::var("APPDIR").unwrap_or("".to_string());
        let mut so_path = "/usr/share/rustdesk/libsciter-gtk.so".to_owned();
        for (prefix, dir) in [
            ("", "/usr"),
            ("", "/app"),
            (&app_dir, "/usr"),
            (&app_dir, "/app"),
        ]
        .iter()
        {
            let path = format!("{prefix}{dir}/share/rustdesk/libsciter-gtk.so");
            if std::path::Path::new(&path).exists() {
                so_path = path;
                break;
            }
        }
        sciter::set_library(&so_path).ok();
    }
    #[cfg(windows)]
    // Check if there is a sciter.dll nearby.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let sciter_dll_path = parent.join("sciter.dll");
            if sciter_dll_path.exists() {
                // Try to set the sciter dll.
                let p = sciter_dll_path.to_string_lossy().to_string();
                log::debug!("Found dll:{}, \n {:?}", p, sciter::set_library(&p));
            }
        }
    }
    // https://github.com/c-smile/sciter-sdk/blob/master/include/sciter-x-types.h
    // https://github.com/rustdesk/rustdesk/issues/132#issuecomment-886069737
    #[cfg(windows)]
    allow_err!(sciter::set_options(sciter::RuntimeOptions::GfxLayer(
        sciter::GFX_LAYER::WARP
    )));
    use sciter::SCRIPT_RUNTIME_FEATURES::*;
    allow_err!(sciter::set_options(sciter::RuntimeOptions::ScriptFeatures(
        ALLOW_FILE_IO as u8 | ALLOW_SOCKET_IO as u8 | ALLOW_EVAL as u8 | ALLOW_SYSINFO as u8
    )));
    let mut frame = sciter::WindowBuilder::main_window().create();
    #[cfg(windows)]
    allow_err!(sciter::set_options(sciter::RuntimeOptions::UxTheming(true)));
    frame.set_title(&crate::get_app_name());
    #[cfg(target_os = "macos")]
    crate::platform::delegate::make_menubar(frame.get_host(), args.is_empty());
    #[cfg(windows)]
    crate::platform::try_set_window_foreground(frame.get_hwnd() as _);
    let page;
    if args.len() > 1 && args[0] == "--play" {
        args[0] = "--connect".to_owned();
        let path: std::path::PathBuf = (&args[1]).into();
        let id = path
            .file_stem()
            .map(|p| p.to_str().unwrap_or(""))
            .unwrap_or("")
            .to_owned();
        args[1] = id;
    }
    if args.is_empty() {
        std::thread::spawn(move || check_zombie());
        crate::common::check_software_update();
        frame.event_handler(UI {});
        frame.sciter_handler(UIHostHandler {});
        page = "index.html";
        // Start pulse audio local server.
        #[cfg(target_os = "linux")]
        std::thread::spawn(crate::ipc::start_pa);
    } else if args[0] == "--install" {
        frame.event_handler(UI {});
        frame.sciter_handler(UIHostHandler {});
        page = "install.html";
    } else if args[0] == "--cm" {
        frame.register_behavior("connection-manager", move || {
            Box::new(cm::SciterConnectionManager::new())
        });
        page = "cm.html";
        *cm::HIDE_CM.lock().unwrap() = crate::ipc::get_config("hide_cm")
            .ok()
            .flatten()
            .unwrap_or_default()
            == "true";
    } else if (args[0] == "--connect"
        || args[0] == "--file-transfer"
        || args[0] == "--port-forward"
        || args[0] == "--rdp")
        && args.len() > 1
    {
        #[cfg(windows)]
        {
            let hw = frame.get_host().get_hwnd();
            crate::platform::windows::enable_lowlevel_keyboard(hw as _);
        }
        let mut iter = args.iter();
        let Some(cmd) = iter.next() else {
            log::error!("Failed to get cmd arg");
            return;
        };
        let cmd = cmd.to_owned();
        let Some(id) = iter.next() else {
            log::error!("Failed to get id arg");
            return;
        };
        let id = id.to_owned();
        let pass = iter.next().unwrap_or(&"".to_owned()).clone();
        let args: Vec<String> = iter.map(|x| x.clone()).collect();
        frame.set_title(&id);
        frame.register_behavior("native-remote", move || {
            let handler =
                remote::SciterSession::new(cmd.clone(), id.clone(), pass.clone(), args.clone());
            #[cfg(not(feature = "flutter"))]
            {
                *CUR_SESSION.lock().unwrap() = Some(handler.inner());
            }
            Box::new(handler)
        });
        page = "remote.html";
    } else {
        log::error!("Wrong command: {:?}", args);
        return;
    }
    #[cfg(feature = "inline")]
    {
        let html = if page == "index.html" {
            inline::get_index()
        } else if page == "cm.html" {
            inline::get_cm()
        } else if page == "install.html" {
            inline::get_install()
        } else {
            inline::get_remote()
        };
        frame.load_html(html.as_bytes(), Some(page));
    }
    #[cfg(not(feature = "inline"))]
    frame.load_file(&format!(
        "file://{}/src/ui/{}",
        std::env::current_dir()
            .map(|c| c.display().to_string())
            .unwrap_or("".to_owned()),
        page
    ));
    let hide_cm = *cm::HIDE_CM.lock().unwrap();
    if !args.is_empty() && args[0] == "--cm" && hide_cm {
        // run_app calls expand(show) + run_loop, we use collapse(hide) + run_loop instead to create a hidden window
        frame.collapse(true);
        frame.run_loop();
        return;
    }
    frame.run_app();
}

struct UI {}

impl UI {
    fn recent_sessions_updated(&self) -> bool {
        recent_sessions_updated()
    }

    fn get_id(&self) -> String {
        ipc::get_id()
    }

    fn temporary_password(&mut self) -> String {
        temporary_password()
    }

    fn update_temporary_password(&self) {
        update_temporary_password()
    }

    fn set_permanent_password(&self, password: String) {
        let _ = set_permanent_password_with_result(password);
    }

    fn is_local_permanent_password_set(&self) -> bool {
        is_local_permanent_password_set()
    }

    fn is_permanent_password_set(&self) -> bool {
        is_permanent_password_set()
    }

    fn get_remote_id(&mut self) -> String {
        LocalConfig::get_remote_id()
    }

    fn set_remote_id(&mut self, id: String) {
        LocalConfig::set_remote_id(&id);
    }

    fn goto_install(&mut self) {
        goto_install();
    }

    fn install_me(&mut self, _options: String, _path: String) {
        install_me(_options, _path, false, false);
    }

    fn update_me(&self, _path: String) {
        update_me(_path);
    }

    fn run_without_install(&self) {
        run_without_install();
    }

    fn show_run_without_install(&self) -> bool {
        show_run_without_install()
    }

    fn get_license(&self) -> String {
        get_license()
    }

    fn get_option(&self, key: String) -> String {
        get_option(key)
    }

    fn get_local_option(&self, key: String) -> String {
        get_local_option(key)
    }

    fn set_local_option(&self, key: String, value: String) {
        set_local_option(key, value);
    }

    fn peer_has_password(&self, id: String) -> bool {
        peer_has_password(id)
    }

    fn forget_password(&self, id: String) {
        forget_password(id)
    }

    fn get_peer_option(&self, id: String, name: String) -> String {
        get_peer_option(id, name)
    }

    fn set_peer_option(&self, id: String, name: String, value: String) {
        set_peer_option(id, name, value)
    }

    fn using_public_server(&self) -> bool {
        crate::using_public_server()
    }

    fn is_incoming_only(&self) -> bool {
        hbb_common::config::is_incoming_only()
    }

    pub fn is_outgoing_only(&self) -> bool {
        hbb_common::config::is_outgoing_only()
    }

    pub fn is_custom_client(&self) -> bool {
        crate::common::is_custom_client()
    }

    pub fn is_disable_settings(&self) -> bool {
        hbb_common::config::is_disable_settings()
    }

    pub fn is_disable_account(&self) -> bool {
        hbb_common::config::is_disable_account()
    }

    pub fn is_disable_installation(&self) -> bool {
        hbb_common::config::is_disable_installation()
    }

    pub fn is_disable_ab(&self) -> bool {
        hbb_common::config::is_disable_ab()
    }

    fn get_options(&self) -> Value {
        let hashmap: HashMap<String, String> =
            serde_json::from_str(&get_options()).unwrap_or_default();
        let mut m = Value::map();
        for (k, v) in hashmap {
            m.set_item(k, v);
        }
        m
    }

    fn test_if_valid_server(&self, host: String, test_with_proxy: bool) -> String {
        test_if_valid_server(host, test_with_proxy)
    }

    fn get_sound_inputs(&self) -> Value {
        Value::from_iter(get_sound_inputs())
    }

    fn set_options(&self, v: Value) {
        let mut m = HashMap::new();
        for (k, v) in v.items() {
            if let Some(k) = k.as_string() {
                if let Some(v) = v.as_string() {
                    if !v.is_empty() {
                        m.insert(k, v);
                    }
                }
            }
        }
        set_options(m);
    }

    fn set_option(&self, key: String, value: String) {
        set_option(key, value);
    }

    fn install_path(&mut self) -> String {
        install_path()
    }

    fn install_options(&self) -> String {
        install_options()
    }

    fn get_socks(&self) -> Value {
        Value::from_iter(get_socks())
    }

    fn set_socks(&self, proxy: String, username: String, password: String) {
        set_socks(proxy, username, password)
    }

    fn is_installed(&self) -> bool {
        is_installed()
    }

    fn get_supported_privacy_mode_impls(&self) -> String {
        serde_json::to_string(&crate::privacy_mode::get_supported_privacy_mode_impl())
            .unwrap_or_default()
    }

    fn is_root(&self) -> bool {
        is_root()
    }

    fn is_release(&self) -> bool {
        #[cfg(not(debug_assertions))]
        return true;
        #[cfg(debug_assertions)]
        return false;
    }

    fn is_share_rdp(&self) -> bool {
        is_share_rdp()
    }

    fn set_share_rdp(&self, _enable: bool) {
        set_share_rdp(_enable);
    }

    fn is_installed_lower_version(&self) -> bool {
        is_installed_lower_version()
    }

    fn closing(&mut self, x: i32, y: i32, w: i32, h: i32) {
        crate::server::input_service::fix_key_down_timeout_at_exit();
        LocalConfig::set_size(x, y, w, h);
    }

    fn get_size(&mut self) -> Value {
        let s = LocalConfig::get_size();
        let mut v = Vec::new();
        v.push(s.0);
        v.push(s.1);
        v.push(s.2);
        v.push(s.3);
        Value::from_iter(v)
    }

    fn get_mouse_time(&self) -> f64 {
        get_mouse_time()
    }

    fn check_mouse_time(&self) {
        check_mouse_time()
    }

    fn get_connect_status(&mut self) -> Value {
        let mut v = Value::array(0);
        let x = get_connect_status();
        v.push(x.status_num);
        v.push(x.key_confirmed);
        v.push(x.id);
        v
    }

    #[inline]
    fn get_peer_value(id: String, p: PeerConfig) -> Value {
        let values = vec![
            id,
            p.info.username.clone(),
            p.info.hostname.clone(),
            p.info.platform.clone(),
            p.options.get("alias").unwrap_or(&"".to_owned()).to_owned(),
        ];
        Value::from_iter(values)
    }

    fn get_peer(&self, id: String) -> Value {
        let c = get_peer(id.clone());
        Self::get_peer_value(id, c)
    }

    fn get_fav(&self) -> Value {
        Value::from_iter(get_fav())
    }

    fn store_fav(&self, fav: Value) {
        let mut tmp = vec![];
        fav.values().for_each(|v| {
            if let Some(v) = v.as_string() {
                if !v.is_empty() {
                    tmp.push(v);
                }
            }
        });
        store_fav(tmp);
    }

    fn get_recent_sessions(&mut self) -> Value {
        // to-do: limit number of recent sessions, and remove old peer file
        let peers: Vec<Value> = PeerConfig::peers(None)
            .drain(..)
            .map(|p| Self::get_peer_value(p.0, p.2))
            .collect();
        Value::from_iter(peers)
    }

    fn get_icon(&mut self) -> String {
        get_icon()
    }

    fn remove_peer(&mut self, id: String) {
        PeerConfig::remove(&id);
    }

    fn remove_discovered(&mut self, id: String) {
        remove_discovered(id);
    }

    fn send_wol(&mut self, id: String) {
        crate::lan::send_wol(id)
    }

    fn new_remote(&mut self, id: String, remote_type: String, force_relay: bool) {
        new_remote(id, remote_type, force_relay)
    }

    fn is_process_trusted(&mut self, _prompt: bool) -> bool {
        is_process_trusted(_prompt)
    }

    fn is_can_screen_recording(&mut self, _prompt: bool) -> bool {
        is_can_screen_recording(_prompt)
    }

    fn is_installed_daemon(&mut self, _prompt: bool) -> bool {
        is_installed_daemon(_prompt)
    }

    fn get_error(&mut self) -> String {
        get_error()
    }

    fn is_login_wayland(&mut self) -> bool {
        is_login_wayland()
    }

    fn current_is_wayland(&mut self) -> bool {
        current_is_wayland()
    }

    fn get_software_update_url(&self) -> String {
        crate::SOFTWARE_UPDATE_URL.lock().unwrap().clone()
    }

    fn get_new_version(&self) -> String {
        get_new_version()
    }

    fn get_version(&self) -> String {
        get_version()
    }

    fn get_fingerprint(&self) -> String {
        get_fingerprint()
    }

    fn get_app_name(&self) -> String {
        get_app_name()
    }

    fn get_software_ext(&self) -> String {
        #[cfg(windows)]
        let p = "exe";
        #[cfg(target_os = "macos")]
        let p = "dmg";
        #[cfg(target_os = "linux")]
        let p = "deb";
        p.to_owned()
    }

    fn get_software_store_path(&self) -> String {
        let mut p = std::env::temp_dir();
        let name = crate::SOFTWARE_UPDATE_URL
            .lock()
            .unwrap()
            .split("/")
            .last()
            .map(|x| x.to_owned())
            .unwrap_or(crate::get_app_name());
        p.push(name);
        format!("{}.{}", p.to_string_lossy(), self.get_software_ext())
    }

    fn create_shortcut(&self, _id: String) {
        #[cfg(windows)]
        create_shortcut(_id)
    }

    fn discover(&self) {
        std::thread::spawn(move || {
            allow_err!(crate::lan::discover());
        });
    }

    fn get_lan_peers(&self) -> String {
        // let peers = get_lan_peers()
        //     .into_iter()
        //     .map(|mut peer| {
        //         (
        //             peer.remove("id").unwrap_or_default(),
        //             peer.remove("username").unwrap_or_default(),
        //             peer.remove("hostname").unwrap_or_default(),
        //             peer.remove("platform").unwrap_or_default(),
        //         )
        //     })
        //     .collect::<Vec<(String, String, String, String)>>();
        serde_json::to_string(&get_lan_peers()).unwrap_or_default()
    }

    fn get_uuid(&self) -> String {
        get_uuid()
    }

    fn open_url(&self, url: String) {
        #[cfg(windows)]
        let p = "explorer";
        #[cfg(target_os = "macos")]
        let p = "open";
        #[cfg(target_os = "linux")]
        let p = if std::path::Path::new("/usr/bin/firefox").exists() {
            "firefox"
        } else {
            "xdg-open"
        };
        allow_err!(std::process::Command::new(p).arg(url).spawn());
    }

    fn change_id(&self, id: String) {
        reset_async_job_status();
        let old_id = self.get_id();
        change_id_shared(id, old_id);
    }

    fn http_request(&self, url: String, method: String, body: Option<String>, header: String) {
        http_request(url, method, body, header)
    }

    fn post_request(&self, url: String, body: String, header: String) {
        post_request(url, body, header)
    }

    fn is_ok_change_id(&self) -> bool {
        hbb_common::machine_uid::get().is_ok()
    }

    fn get_async_job_status(&self) -> String {
        get_async_job_status()
    }

    fn get_http_status(&self, url: String) -> Option<String> {
        get_async_http_status(url)
    }

    fn t(&self, name: String) -> String {
        crate::client::translate(name)
    }

    fn is_xfce(&self) -> bool {
        crate::platform::is_xfce()
    }

    fn get_api_server(&self) -> String {
        get_api_server()
    }

    fn has_hwcodec(&self) -> bool {
        has_hwcodec()
    }

    fn has_vram(&self) -> bool {
        has_vram()
    }

    fn get_langs(&self) -> String {
        get_langs()
    }

    fn video_save_directory(&self, root: bool) -> String {
        video_save_directory(root)
    }

    fn handle_relay_id(&self, id: String) -> String {
        handle_relay_id(&id).to_owned()
    }

    fn get_login_device_info(&self) -> String {
        get_login_device_info_json()
    }

    fn support_remove_wallpaper(&self) -> bool {
        support_remove_wallpaper()
    }

    fn has_valid_2fa(&self) -> bool {
        has_valid_2fa()
    }

    fn generate2fa(&self) -> String {
        generate2fa()
    }

    pub fn verify2fa(&self, code: String) -> bool {
        verify2fa(code)
    }

    fn verify_login(&self, raw: String, id: String) -> bool {
        crate::verify_login(&raw, &id)
    }

    fn generate_2fa_img_src(&self, data: String) -> String {
        let v = qrcode_generator::to_png_to_vec(data, qrcode_generator::QrCodeEcc::Low, 128)
            .unwrap_or_default();
        let s = hbb_common::sodiumoxide::base64::encode(
            v,
            hbb_common::sodiumoxide::base64::Variant::Original,
        );
        format!("data:image/png;base64,{s}")
    }

    pub fn check_hwcodec(&self) {
        check_hwcodec()
    }

    fn is_option_fixed(&self, key: String) -> bool {
        crate::ui_interface::is_option_fixed(&key)
    }

    fn get_builtin_option(&self, key: String) -> String {
        crate::ui_interface::get_builtin_option(&key)
    }

    fn is_remote_modify_enabled_by_control_permissions(&self) -> String {
        match crate::ui_interface::is_remote_modify_enabled_by_control_permissions() {
            Some(true) => "true",
            Some(false) => "false",
            None => "",
        }
        .to_string()
    }
}

impl sciter::EventHandler for UI {
    sciter::dispatch_script_call! {
        fn t(String);
        fn get_api_server();
        fn is_xfce();
        fn using_public_server();
        fn is_custom_client();
        fn is_outgoing_only();
        fn is_incoming_only();
        fn is_disable_settings();
        fn is_disable_account();
        fn is_disable_installation();
        fn is_disable_ab();
        fn get_id();
        fn temporary_password();
        fn update_temporary_password();
        fn set_permanent_password(String);
        fn is_local_permanent_password_set();
        fn is_permanent_password_set();
        fn get_remote_id();
        fn set_remote_id(String);
        fn closing(i32, i32, i32, i32);
        fn get_size();
        fn new_remote(String, String, bool);
        fn send_wol(String);
        fn remove_peer(String);
        fn remove_discovered(String);
        fn get_connect_status();
        fn get_mouse_time();
        fn check_mouse_time();
        fn get_recent_sessions();
        fn get_peer(String);
        fn get_fav();
        fn store_fav(Value);
        fn recent_sessions_updated();
        fn get_icon();
        fn install_me(String, String);
        fn is_installed();
        fn get_supported_privacy_mode_impls();
        fn is_root();
        fn is_release();
        fn set_socks(String, String, String);
        fn get_socks();
        fn is_share_rdp();
        fn set_share_rdp(bool);
        fn is_installed_lower_version();
        fn install_path();
        fn install_options();
        fn goto_install();
        fn is_process_trusted(bool);
        fn is_can_screen_recording(bool);
        fn is_installed_daemon(bool);
        fn get_error();
        fn is_login_wayland();
        fn current_is_wayland();
        fn get_options();
        fn get_option(String);
        fn get_local_option(String);
        fn set_local_option(String, String);
        fn get_peer_option(String, String);
        fn peer_has_password(String);
        fn forget_password(String);
        fn set_peer_option(String, String, String);
        fn get_license();
        fn test_if_valid_server(String, bool);
        fn get_sound_inputs();
        fn set_options(Value);
        fn set_option(String, String);
        fn get_software_update_url();
        fn get_new_version();
        fn get_version();
        fn get_fingerprint();
        fn update_me(String);
        fn show_run_without_install();
        fn run_without_install();
        fn get_app_name();
        fn get_software_store_path();
        fn get_software_ext();
        fn open_url(String);
        fn change_id(String);
        fn get_async_job_status();
        fn post_request(String, String, String);
        fn is_ok_change_id();
        fn create_shortcut(String);
        fn discover();
        fn get_lan_peers();
        fn get_uuid();
        fn has_hwcodec();
        fn has_vram();
        fn get_langs();
        fn video_save_directory(bool);
        fn handle_relay_id(String);
        fn get_login_device_info();
        fn support_remove_wallpaper();
        fn has_valid_2fa();
        fn generate2fa();
        fn generate_2fa_img_src(String);
        fn verify2fa(String);
        fn check_hwcodec();
        fn verify_login(String, String);
        fn is_option_fixed(String);
        fn get_builtin_option(String);
        fn is_remote_modify_enabled_by_control_permissions();
    }
}

impl sciter::host::HostHandler for UIHostHandler {
    fn on_graphics_critical_failure(&mut self) {
        log::error!("Critical rendering error: e.g. DirectX gfx driver error. Most probably bad gfx drivers.");
    }
}

#[cfg(not(target_os = "linux"))]
fn get_sound_inputs() -> Vec<String> {
    let mut out = Vec::new();
    use cpal::traits::{DeviceTrait, HostTrait};
    let host = cpal::default_host();
    if let Ok(devices) = host.devices() {
        for device in devices {
            if device.default_input_config().is_err() {
                continue;
            }
            if let Ok(name) = device.name() {
                out.push(name);
            }
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn get_sound_inputs() -> Vec<String> {
    crate::platform::linux::get_pa_sources()
        .drain(..)
        .map(|x| x.1)
        .collect()
}

// sacrifice some memory
pub fn value_crash_workaround(values: &[Value]) -> Arc<Vec<Value>> {
    let persist = Arc::new(values.to_vec());
    STUPID_VALUES.lock().unwrap().push(persist.clone());
    persist
}

pub fn get_icon() -> String {
    // 128x128
    #[cfg(target_os = "macos")]
    // 128x128 on 160x160 canvas, then shrink to 128, mac looks better with padding
    {
        "data:image/png;base64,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".into()
    }
    #[cfg(not(target_os = "macos"))] // 128x128 no padding
    {
        "data:image/png;base64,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".into()
    }
}
