//! Controlled-side ticket rendering, main window wiring, and `UiHost`.

use slint::ComponentHandle as _;

use super::*;

pub(super) fn fresh_ticket(
    node: &NodeEndpoint,
    window: &MainWindowHandle,
    current_ticket: &Mutex<String>,
    tokens: &TicketTokens,
) -> Result<Ticket, AppError> {
    let token = generate_token().map_err(|e| AppError::Startup(format!("生成令牌：{e}")))?;
    let ticket = new_ticket(node.addr.clone(), token, TICKET_TTL)
        .map_err(|e| AppError::Startup(format!("生成票据：{e}")))?;
    tokens.insert(ticket.token, ticket.expires_unix_ms);
    let text = ticket.encode_to_string();
    *lock_shared(current_ticket) = text.clone();
    window.set_ticket(text.clone());
    let qr_text = text.clone();
    window.dispatch(move |ui| ui.set_ticket_qr(ticket_qr_image(&qr_text)));
    println!("TICKET {text}");
    let _ = std::io::stdout().flush();
    Ok(ticket)
}

fn ticket_qr_image(text: &str) -> slint::Image {
    const SCALE: i32 = 8;
    const QUIET: i32 = 4;
    let qr = match qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium) {
        Ok(qr) => qr,
        Err(error) => {
            tracing::warn!(error = %error, "票据文本放不进二维码，本票不显示二维码");
            return slint::Image::default();
        }
    };
    let modules = qr.size() + QUIET * 2;
    let side = (modules * SCALE) as u32;
    let mut buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(side, side);
    let stride = buffer.width() as usize;
    let pixels = buffer.make_mut_slice();
    for pixel in pixels.iter_mut() {
        *pixel = slint::Rgba8Pixel {
            r: 255,
            g: 255,
            b: 255,
            a: 255,
        };
    }
    for y in 0..qr.size() {
        for x in 0..qr.size() {
            if !qr.get_module(x, y) {
                continue;
            }
            for dy in 0..SCALE {
                for dx in 0..SCALE {
                    let px = ((x + QUIET) * SCALE + dx) as usize;
                    let py = ((y + QUIET) * SCALE + dy) as usize;
                    pixels[py * stride + px] = slint::Rgba8Pixel {
                        r: 0,
                        g: 0,
                        b: 0,
                        a: 255,
                    };
                }
            }
        }
    }
    slint::Image::from_rgba8(buffer)
}

pub(super) fn ticket_remaining(ticket: &Ticket) -> Duration {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    Duration::from_millis(ticket.expires_unix_ms.saturating_sub(now_ms))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_ui(
    requests_tx: UnboundedSender<Request>,
    prompt_tx: mpsc::Sender<PromptAnswer>,
    current_ticket: Arc<Mutex<String>>,
    allow_tx: tokio::sync::watch::Sender<bool>,
    window_tx: std::sync::mpsc::Sender<MainWindowHandle>,
    globals: &UiGlobals,
    gpu: Arc<Gpu>,
    runtime: tokio::runtime::Handle,
    controlling: Arc<Mutex<Option<String>>>,
    active_outgoing: ActiveOutgoing,
    presence_reload: tokio::sync::watch::Sender<u64>,
    trust_flag: Arc<AtomicBool>,
    tray_active: Arc<AtomicBool>,
    quitting: Arc<AtomicBool>,
) -> Result<Box<dyn UiHandle>, std::string::String> {
    let window = MainWindowHandle::new().map_err(|e| format!("创建主窗口失败：{e}"))?;
    window.set_status("启动中".into());
    window.set_page("assist".into());
    window.set_settings_section("machine".into());
    window.set_allow_remote(true);
    window.set_code_visible(false);
    window.set_product_version(env!("CARGO_PKG_VERSION").into());
    window.set_device_name(local_host_name());
    window.set_devices(vec![local_device()]);
    window.set_lan_discovery(true);
    window.set_overlay_show(true);
    window.set_footer_status("局域网直连就绪".into(), true);

    match crate::paths::data_dir() {
        Ok(data_dir) => {
            match SettingsStore::open(&data_dir)
                .and_then(|store| store.load())
                .map_err(|e| AppError::Startup(format!("设置存储：{e}")))
            {
                Ok(file) => {
                    let has_server = !file.server_url.trim().is_empty();
                    window.set_recent_devices(settings_ui::recent_device_items(&file));
                    window.set_overlay_show(file.overlay_show);
                    window.set_machine_alias(file.device_alias);
                    window.set_server_url(file.server_url);
                    window.set_registration_code(file.registration_code);
                    window.set_lan_discovery(file.lan_discovery);
                    if has_server {
                        window.set_network_status("正在连接目录服务器…".into(), "info");
                        window.set_footer_status("正在连接目录服务器…".into(), false);
                    }
                }
                Err(error) => {
                    tracing::warn!(error = %error, "settings.json 没有读出来，设置页显示默认值")
                }
            }
            let security = security_ui::load_security_at(&data_dir).unwrap_or_else(|error| {
                tracing::warn!(error = %error, "安全设置没有读出来，设置页显示默认值");
                settings_ui::SecuritySettings {
                    code: true,
                    prompt: true,
                    dual: false,
                    refresh: CodeRefresh::AfterSession,
                }
            });
            window.set_security_mode(security.code, security.prompt, security.dual);
            window.set_auth_summary(settings_ui::format_auth_summary(&security));
            window.set_security_refresh(security.refresh);
            security_ui::refresh_trusted_devices(&window, &data_dir);
        }
        Err(error) => {
            tracing::warn!(error = %error, "数据目录不可用，设置页显示默认值");
        }
    }

    let tx = requests_tx.clone();
    window.on_new_ticket(move || {
        let _ = tx.send(Request::NewTicket);
    });
    let tx = requests_tx.clone();
    let disc_outgoing = Arc::clone(&active_outgoing);
    window.on_disconnect_all(move || {
        disconnect_active_outgoing(&disc_outgoing);
        let _ = tx.send(Request::Disconnect);
    });
    let tx = prompt_tx.clone();
    window.on_allow_control(move || {
        let _ = tx.try_send(PromptAnswer::Control);
    });
    let tx = prompt_tx.clone();
    window.on_allow_view(move || {
        let _ = tx.try_send(PromptAnswer::View);
    });
    let tx = prompt_tx.clone();
    window.on_reject(move || {
        let _ = tx.try_send(PromptAnswer::Reject);
    });
    window.on_trust_changed({
        let trust_flag = Arc::clone(&trust_flag);
        move |checked: bool| trust_flag.store(checked, Ordering::Relaxed)
    });
    let ticket_cell = Arc::clone(&current_ticket);
    let ticket_window = window.clone();
    window.on_copy_ticket(move || copy_ticket(&ticket_cell, &ticket_window));

    let toggle = window.clone();
    window.on_toggle_allow_remote(move || {
        if let Some(ui) = toggle.component().upgrade() {
            let next = !ui.get_allow_remote();
            ui.set_allow_remote(next);
            let _ = allow_tx.send(next);
        }
    });

    let nav = window.clone();
    window.on_edit_code(move || {
        nav.set_settings_section("security".into());
        nav.set_page("settings".into());
    });

    let share = window.clone();
    window.on_copy_and_share(move || {
        if let Some(ui) = share.component().upgrade() {
            let id = ui.get_device_id().replace('\u{2009}', "");
            let code = ui.get_device_code().to_string();
            if id == "未注册" || code.is_empty() {
                ui.set_detail("还没有可分享的本设备信息".into());
                return;
            }
            match copy_text_to_clipboard(&format!("本设备ID：{id}\n本设备验证码：{code}"))
            {
                Ok(()) => ui.set_detail("已复制本设备ID与验证码".into()),
                Err(error) => {
                    tracing::warn!(error = %error, "复制并分享失败");
                    ui.set_detail(format!("复制失败：{error}").into());
                }
            }
        }
    });

    let nav = window.clone();
    window.on_select_page(move |page| nav.set_page(page.to_string()));
    let nav = window.clone();
    window.on_select_device(move |id| {
        nav.set_selected_device(id.to_string());
        nav.set_page("devices".into());
    });
    let nav = window.clone();
    window.on_select_settings(move |section| {
        nav.set_settings_section(section.to_string());
        nav.set_page("settings".into());
    });

    security_ui::register_settings_callbacks_with_reload(&window, &runtime, Some(presence_reload));

    let visible = std::cell::Cell::new(false);
    let reveal = window.clone();
    window.on_reveal_code(move || {
        visible.set(!visible.get());
        reveal.set_code_visible(visible.get());
    });

    let shared = Arc::new(LaunchShared {
        gpu,
        device: globals.device.clone(),
        queue: globals.queue.clone(),
        runtime,
        flight: Arc::new(AtomicBool::new(false)),
        controlling,
        active_outgoing,
    });

    let autofill_off = std::rc::Rc::new(std::cell::Cell::new(false));

    let show_active = Arc::clone(&shared.active_outgoing);
    window.on_show_stream_window(move || {
        if let Some((_, stream_window)) = lock_shared(&show_active).as_ref() {
            stream_window.show_and_raise();
        }
    });

    let connect = window.clone();
    let connect_shared = Arc::clone(&shared);
    window.on_connect(move || {
        if let Some(ui) = connect.component().upgrade() {
            let raw_partner = ui.get_partner_id().to_string();
            let raw_code = ui.get_partner_code().to_string();
            let (partner, parsed_code) = match yq_core::settings::parse_share_text(&raw_partner) {
                Some((id, opt_code)) => {
                    if id != raw_partner {
                        ui.set_partner_id(id.clone().into());
                    }
                    if let Some(ref c) = opt_code
                        && raw_code.trim().is_empty()
                    {
                        ui.set_partner_code(c.clone().into());
                    }
                    (id, opt_code)
                }
                None => (raw_partner.trim().to_owned(), None),
            };
            let code = if !raw_code.trim().is_empty() {
                Some(raw_code.trim().to_owned())
            } else {
                parsed_code
            };
            dispatch_connect(&connect, partner.trim(), code, false, &connect_shared);
        }
    });
    let edit_win = window.clone();
    let edit_autofill_off = std::rc::Rc::clone(&autofill_off);
    window.on_partner_id_edited(move |raw| {
        if edit_autofill_off.get() {
            return;
        }
        let raw_str = raw.as_str();
        let looks_like_paste = raw_str.contains('\n')
            || raw_str.contains('：')
            || raw_str.contains(':')
            || (raw_str.trim().starts_with("YQ1.") && raw_str != raw_str.trim());
        if !looks_like_paste {
            return;
        }
        if let Some((id, opt_code)) = yq_core::settings::parse_share_text(raw_str)
            && let Some(ui) = edit_win.component().upgrade()
        {
            if id != raw_str {
                ui.set_partner_id(id.into());
            }
            if let Some(code) = opt_code {
                ui.set_partner_code(code.into());
                ui.set_assist_hint("已自动识别粘贴的设备ID与验证码".into());
                ui.set_assist_hint_dismissible(true);
            }
        }
    });
    let recent_win = window.clone();
    let recent_shared = Arc::clone(&shared);
    window.on_connect_recent(move |id| {
        let id = id.to_string();
        let code = recent_win.component().upgrade().and_then(|ui| {
            let prev = ui.get_partner_id().to_string();
            let same_target = prev.trim() == id.trim();
            ui.set_partner_id(id.clone().into());
            if !same_target {
                ui.set_partner_code(String::new().into());
                None
            } else {
                let c = ui.get_partner_code().to_string();
                (!c.trim().is_empty()).then(|| c.trim().to_owned())
            }
        });
        dispatch_connect(&recent_win, id.trim(), code, false, &recent_shared);
    });
    let enter = window.clone();
    let enter_shared = Arc::clone(&shared);
    window.on_enter_desktop(move |id| {
        let id = id.to_string();
        if id != "local" {
            dispatch_connect(&enter, id.trim(), None, false, &enter_shared);
        }
    });
    let transfer = window.clone();
    let transfer_shared = Arc::clone(&shared);
    window.on_file_transfer(move |id| {
        let id = id.to_string();
        if id != "local" {
            dispatch_connect(&transfer, id.trim(), None, true, &transfer_shared);
        }
    });

    let dismiss = window.clone();
    let off = std::rc::Rc::clone(&autofill_off);
    window.on_dismiss_hint(move || {
        off.set(true);
        dismiss.set_assist_hint(String::new());
    });

    let drag_win = window.clone();
    window.on_start_drag(move || {
        if let Some(ui) = drag_win.component().upgrade() {
            use slint::winit_030::WinitWindowAccessor as _;
            let _ = ui
                .window()
                .with_winit_window(|winit_window| winit_window.drag_window());
        }
    });
    let title = window.clone();
    window.on_minimize(move || title.minimize());
    let title = window.clone();
    let close_tray = Arc::clone(&tray_active);
    let close_quit = Arc::clone(&quitting);
    window.on_close_window(move || {
        if close_tray.load(Ordering::Acquire) && !close_quit.load(Ordering::Acquire) {
            title.hide_to_tray();
        } else {
            let _ = title.hide();
        }
    });
    if let Some(ui) = window.component().upgrade() {
        let req_tray = Arc::clone(&tray_active);
        let req_quit = Arc::clone(&quitting);
        let req_win = window.clone();
        ui.window().on_close_requested(move || {
            if req_tray.load(Ordering::Acquire) && !req_quit.load(Ordering::Acquire) {
                req_win.hide_to_tray();
                slint::CloseRequestResponse::KeepWindowShown
            } else {
                slint::CloseRequestResponse::HideWindow
            }
        });
    }

    window.show().map_err(|e| format!("显示主窗口失败：{e}"))?;
    if !autofill_off.get()
        && let Ok(Some(text)) = WinClipboard::new().text()
        && let Some((id, opt_code)) = yq_core::settings::parse_share_text(&text)
    {
        window.set_partner_id(id.clone());
        if let Some(code) = opt_code {
            window.set_partner_code(code);
            window.set_autofill_hint("已根据剪贴板自动填入设备ID与验证码".into());
        } else if id.starts_with("YQ1.") {
            window.set_autofill_hint("已根据剪贴板自动填入连接票据".into());
        } else {
            window.set_autofill_hint("已根据剪贴板自动填入设备ID".into());
        }
    }
    let _ = window_tx.send(window);
    Ok(Box::new(NoCleanup))
}

fn copy_ticket(current_ticket: &Mutex<String>, window: &MainWindowHandle) {
    let text = lock_shared(current_ticket).clone();
    if text.is_empty() {
        window.set_detail("还没有可复制的票据".into());
        return;
    }
    match copy_text_to_clipboard(&text) {
        Ok(()) => window.set_detail("已复制到剪贴板".into()),
        Err(error) => {
            tracing::warn!(error = %error, "复制到剪贴板失败");
            window.set_detail(format!("复制失败：{error}"));
        }
    }
}

fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    WinClipboard::new()
        .set_text(text)
        .map_err(|e| e.to_string())
}

/// 界面线程托管：所有权槽 + 存活探测 + 看护线程。controlled 和 controller 共用。
#[derive(Clone)]
pub struct UiHost {
    slot: Arc<Mutex<Option<UiThread>>>,
    gone_rx: watch::Receiver<bool>,
    #[allow(dead_code)]
    gone_tx: Option<watch::Sender<bool>>,
    joined: Arc<Mutex<Option<Result<(), String>>>>,
    joined_ready: Arc<Notify>,
}

impl UiHost {
    #[doc(hidden)]
    pub fn detached() -> Self {
        let (gone_tx, gone_rx) = watch::channel(false);
        Self {
            slot: Arc::new(Mutex::new(None)),
            gone_rx,
            gone_tx: Some(gone_tx),
            joined: Arc::new(Mutex::new(None)),
            joined_ready: Arc::new(Notify::new()),
        }
    }

    pub fn spawn(
        gpu: &Gpu,
        build: impl FnOnce(&UiGlobals) -> Result<Box<dyn UiHandle>, String> + Send + 'static,
        start_timeout: Duration,
    ) -> Result<Self, String> {
        let ui = spawn_ui_thread(gpu, build)?;
        let started = ui.wait_started(start_timeout);
        let slot = Arc::new(Mutex::new(Some(ui)));
        started?;

        let (gone_tx, gone_rx) = watch::channel(false);
        let joined = Arc::new(Mutex::new(None));
        let joined_ready = Arc::new(Notify::new());
        let watch_slot = Arc::clone(&slot);
        let watch_joined = Arc::clone(&joined);
        let watch_ready = Arc::clone(&joined_ready);
        std::thread::Builder::new()
            .name("ui-watch".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(WATCH_POLL);
                    if slint::invoke_from_event_loop(|| {}).is_err() {
                        break;
                    }
                }
                let _ = gone_tx.send(true);
                let joined = lock_shared(&watch_slot)
                    .take()
                    .map(|ui| ui.join())
                    .unwrap_or(Ok(()));
                *lock_shared(&watch_joined) = Some(joined);
                watch_ready.notify_one();
            })
            .map_err(|e| format!("spawn ui-watch: {e}"))?;

        Ok(Self {
            slot,
            gone_rx,
            gone_tx: None,
            joined,
            joined_ready,
        })
    }

    pub(crate) fn gone(&self) -> watch::Receiver<bool> {
        self.gone_rx.clone()
    }

    pub(crate) fn shutdown_ui(&self) {
        if let Some(ui) = lock_shared(&self.slot).as_ref() {
            ui.shutdown();
        }
    }

    async fn wait_joined(&self, bound: Duration) {
        let deadline = Instant::now() + bound;
        loop {
            if let Some(result) = lock_shared(&self.joined).take() {
                if let Err(reason) = result {
                    tracing::warn!(reason = %reason, "界面线程以错误结束");
                }
                return;
            }
            if Instant::now() >= deadline {
                tracing::warn!("界面线程没有在 {} s 内结束", bound.as_secs());
                return;
            }
            let _ = tokio::time::timeout_at(deadline.into(), self.joined_ready.notified()).await;
        }
    }
}

#[allow(clippy::let_and_return)]
pub(crate) async fn with_ui_teardown<T>(
    host: &UiHost,
    bound: Duration,
    body: impl std::future::Future<Output = T>,
) -> T {
    let result = body.await;
    host.shutdown_ui();
    host.wait_joined(bound).await;
    result
}

pub(crate) struct NoCleanup;

impl UiHandle for NoCleanup {
    fn shutdown(&self) {}
}

pub(crate) fn lock_shared<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
