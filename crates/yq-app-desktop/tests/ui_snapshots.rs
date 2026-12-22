//! 主窗口各状态的截图与像素断言，全部无窗口（`MinimalSoftwareWindow` +
//! 软件渲染，见 `common/snapshots.rs`）。快照不只是留影：四条断言盯住
//! 参考稿的关键视觉——
//! 1. 侧边栏当前项左边的主色竖条；
//! 2. 验证码遮盖时画的是圆点：换一组数字画面一字不变，显示时才变；
//! 3. 「连接」按钮在伙伴 ID 为空时是灰的、填了才变主色蓝；
//! 4. 授权提示是模态：盖住页面、收起后恢复原样。
//!
//! PNG 写到环境变量 `YQ_UI_SNAPSHOT_DIR` 指的目录（未设置则只断言不写）。
//! 样例数据都是假的：票据文本不指向任何真实节点。

#[path = "common/snapshots.rs"]
mod snapshots;

use std::rc::Rc;

use slint::{ComponentHandle as _, platform::software_renderer::MinimalSoftwareWindow};

use yq_app_desktop::ui::{DeviceItem, MainWindowHandle};

use snapshots::{
    HEIGHT, WIDTH, buffers_equal, count_color, count_color_in, last_window, on_ui_thread, render,
    save_png, snapshot_dir,
};

/// 主题里的主色蓝（#3370FF）、窗口底色（#F5F6F8）、提示条底（#E8F3FF），
/// 断言直接引用同一组值。
const PRIMARY: (u8, u8, u8) = (0x33, 0x70, 0xFF);
const WINDOW_BG: (u8, u8, u8) = (0xF5, 0xF6, 0xF8);
const HINT_BG: (u8, u8, u8) = (0xE8, 0xF3, 0xFF);

/// 票据行里二维码方块（96×96）的中心：方块会插在票据输入框（右缘约 x=717）
/// 与「复制」按钮（左缘约 x=733）之间、行内垂直居中（行约 y=283..355，中心
/// y≈319）。本计划从不画它，默认渲染里这 10×10 应全是票据行的底色
/// （Theme.window-bg，断言依此盯住「默认不画方块」）。
const QR_CENTRE: (u32, u32) = (725, 319);

/// 「允许他人远程协助」开关在画面上的位置（本设备卡片标题行的右端，
/// 约 x=908..944、y=161..179）。区域约定同 count_color_in：(x0, x1, y0, y1)。
const TOGGLE_REGION: (u32, u32, u32, u32) = (860, 968, 140, 200);

/// 「复制并分享」按钮在画面上的位置（本设备卡片正文行的右端，约
/// x=723..816、y=205..245）。区域约定同 count_color_in：(x0, x1, y0, y1)。
const SHARE_REGION: (u32, u32, u32, u32) = (700, 830, 195, 260);

/// 一台在线的 Windows 设备（设备页用）。
fn sample_devices(controlled: bool) -> Vec<DeviceItem> {
    vec![DeviceItem {
        id: "dev-1".into(),
        name: "公司电脑".into(),
        platform: "windows".into(),
        online: true,
        controlled,
    }]
}

/// 远程协助页的样例窗口（参考 §2 的画面：样例 ID、遮盖的验证码、假票据）。
/// 返回句柄和它用的软件窗口。
fn assist_window() -> (MainWindowHandle, Rc<MinimalSoftwareWindow>) {
    let handle = MainWindowHandle::new().unwrap();
    handle.set_page("assist".into());
    handle.set_devices(sample_devices(false));
    handle.set_selected_device(String::new());
    handle.set_device_name("公司电脑".into());
    handle.set_device_id("293874622".into());
    handle.set_device_code("12345678".into());
    handle.set_code_visible(false);
    handle.set_allow_remote(true);
    handle.set_ticket("YQ1.c2FtcGxlLXRpY2tldC1zYW1wbGU=".into());
    handle.set_product_version("0.1.0".into());
    handle.set_settings_section("machine".into());
    handle.set_prompting(false);
    handle.set_assist_hint(String::new());
    handle.set_partner_id(String::new());
    handle.set_partner_code(String::new());
    // 快照的逻辑尺寸：1000×700（无头平台的缩放系数是 1，逻辑像素即物理像素）。
    if let Some(ui) = handle.component().upgrade() {
        ui.window()
            .set_size(slint::PhysicalSize::new(WIDTH, HEIGHT));
    }
    handle.show().unwrap();
    let window = last_window();
    assert_eq!(window.scale_factor(), 1.0);
    (handle, window)
}

/// `YQ_UI_SNAPSHOT_DIR` 设置了就写一张 PNG。
fn save(name: &str, image: &slint::SharedPixelBuffer<slint::Rgba8Pixel>) {
    if let Some(dir) = snapshot_dir() {
        save_png(&dir, name, image);
    }
}

#[test]
fn the_selected_sidebar_row_draws_its_blue_bar() {
    on_ui_thread(|| {
        let (handle, window) = assist_window();
        let image = render(&window);
        save("assist.png", &image);
        // 当前导航项（远程协助）左边有一条 3px 主色竖条：侧边栏内边距是 8px，
        // 竖条就在最左 16 列里。底色和卡片都不是主色，这个断言只对竖条成立。
        let bar = count_color(&image, PRIMARY.0, PRIMARY.1, PRIMARY.2, 2, Some(16));
        assert!(
            bar > 0,
            "侧边栏当前项没有主色竖条（最左 16 列数到 {bar} 个）"
        );
        // 票据二维码本计划从不设置：方块的中心上应该只有票据行的底色
        // （Theme.window-bg）。「连接票据（局域网直连）」这一行没画出来时，
        // 这个位置是卡片白或别的什么，同样失败。
        let row_bg = count_color_in(
            &image,
            (
                QR_CENTRE.0 - 5,
                QR_CENTRE.0 + 5,
                QR_CENTRE.1 - 5,
                QR_CENTRE.1 + 5,
            ),
            WINDOW_BG,
            2,
        );
        assert!(
            row_bg >= 90,
            "票据行的二维码方块不该默认画出（中心 10×10 里行底色 {row_bg} 个）"
        );
        // 「允许他人远程协助」的开关本计划禁用（2A 才接允许被控的逻辑），
        // 但禁用不许说谎：被控端今天恒为允许（喂进来的 true），轨道就是
        // 主色蓝，不是灰的「关」。
        let toggle_on = count_color_in(&image, TOGGLE_REGION, PRIMARY, 2);
        assert!(
            toggle_on > 100,
            "开关没有显示喂进来的允许状态（区域里主色只有 {toggle_on} 个）"
        );
        // 「复制并分享」同样禁用（2A 才有 ID/验证码可复制）：按钮底是禁用灰
        // （#E5E6EB），不再是可用按钮的白底。容差 0：把可用的白底边线
        // （#E5E7EB）排除在外。
        let share = count_color_in(&image, SHARE_REGION, (0xE5, 0xE6, 0xEB), 0);
        assert!(
            share > 1000,
            "复制并分享没有呈现禁用态（区域里禁用灰只有 {share} 个）"
        );
        // 同一个禁用的开关，值翻成假也要跟着灰——两个方向都 pin 住。轨道
        // 的换色有 120ms 的动画：等它走完再渲染（无头环境要手动跑定时器）。
        handle.set_allow_remote(false);
        std::thread::sleep(std::time::Duration::from_millis(150));
        slint::platform::update_timers_and_animations();
        let toggle_off = count_color_in(&render(&window), TOGGLE_REGION, PRIMARY, 2);
        assert!(
            toggle_off == 0,
            "开关没有跟随假值变灰（区域里还有 {toggle_off} 个主色像素）"
        );
    });
}

#[test]
fn the_masked_code_hides_the_digits() {
    on_ui_thread(|| {
        let (handle, window) = assist_window();
        // 遮盖时换一组验证码再渲染：画面必须一字不差——遮盖行画的是圆点，
        // 不是数字本身。
        let masked_a = render(&window);
        save("assist.png", &masked_a);
        handle.set_device_code("87654321".into());
        let masked_b = render(&window);
        handle.set_code_visible(true);
        let revealed = render(&window);
        save("assist-revealed.png", &revealed);
        assert!(
            buffers_equal(&masked_a, &masked_b),
            "遮盖行画出了验证码本身：换一组数字画面就变了"
        );
        assert!(
            !buffers_equal(&masked_a, &revealed),
            "code-visible 没有改变验证码那一行"
        );
    });
}

#[test]
fn the_connect_button_turns_blue_with_a_partner_id() {
    on_ui_thread(|| {
        let (handle, window) = assist_window();
        let empty = render(&window);
        handle.set_partner_id("YQ1.c2FtcGxlLXRpY2tldA==".into());
        let filled = render(&window);
        save("assist-partner.png", &filled);
        // 主色像素只在「连接」按钮上增减（侧边栏竖条、开关两轮同值相抵）：
        // 填了伙伴 ID 之后必须多出按钮面积量级的主色。
        let grey = count_color(&empty, PRIMARY.0, PRIMARY.1, PRIMARY.2, 2, None);
        let blue = count_color(&filled, PRIMARY.0, PRIMARY.1, PRIMARY.2, 2, None);
        assert!(
            blue > grey + 1000,
            "「连接」按钮没有随伙伴 ID 变主色蓝（空 {grey} 个，填后 {blue} 个）"
        );
    });
}

/// 「本机正在被远程控制」是窗口级的事实（本机自己的被控会话），与设备页
/// 的「被控中」（选中设备正被本机控制）分开：前者在远程协助页压一条横条，
/// 后者只在选中设备 controlled 时出现在设备页。两个位各管各的页面。
#[test]
fn the_window_being_controlled_bar_is_a_fact_of_its_own() {
    on_ui_thread(|| {
        let (handle, window) = assist_window();
        let plain = render(&window);
        let plain_bar = count_color(&plain, HINT_BG.0, HINT_BG.1, HINT_BG.2, 2, None);
        handle.set_being_controlled(true);
        let controlled = render(&window);
        save("assist-being-controlled.png", &controlled);
        // 远程协助页出现「本机正在被远程控制」的横条：提示条底色的像素
        // 多出一根横条的量（横条约 660×44 ≈ 29000 个）。
        let bar = count_color(&controlled, HINT_BG.0, HINT_BG.1, HINT_BG.2, 2, None);
        assert!(
            bar > plain_bar + 10000,
            "being-controlled 没有在远程协助页压出横条（前 {plain_bar} 个，后 {bar} 个）"
        );
        // 另一个事实不受牵连：选中设备没有被本机控制时，设备页不出现
        // 「被控中」的信息条——哪怕本机正在被远程控制。
        handle.set_page("devices".into());
        handle.set_selected_device("dev-1".into());
        let device_page = render(&window);
        let device_bar = count_color(&device_page, HINT_BG.0, HINT_BG.1, HINT_BG.2, 2, None);
        assert!(
            device_bar < 1000,
            "窗口级的被控事实泄漏到了未被控设备的页面（{device_bar} 个提示底像素）"
        );
        // 设备自己的 controlled 照旧点亮设备页的信息条。
        handle.set_devices(sample_devices(true));
        let device_controlled = render(&window);
        save("device-controlled.png", &device_controlled);
        let lit = count_color(&device_controlled, HINT_BG.0, HINT_BG.1, HINT_BG.2, 2, None);
        assert!(
            lit > 10000,
            "选中设备的 controlled 没有点亮设备页的「被控中」信息条（{lit} 个）"
        );
    });
}

/// 提示条要容得下 brief 指定的长句（按设备 ID 连接的说明）：一行放不下
/// 就折行，不许省略号截断。短提示一行，长提示两行——提示条底色的像素
/// 量说出条的高度。
#[test]
fn the_hint_bar_wraps_the_long_hint() {
    on_ui_thread(|| {
        let (handle, window) = assist_window();
        handle.set_assist_hint("已根据剪贴板自动填入连接票据".into());
        let short = render(&window);
        handle.set_assist_hint(
            "按设备 ID 连接在第 2A 步提供：现在可以把对方的连接票据粘贴到“伙伴的设备ID”里。".into(),
        );
        let long = render(&window);
        save("assist-hint.png", &long);
        let short_bar = count_color(&short, HINT_BG.0, HINT_BG.1, HINT_BG.2, 2, None);
        let long_bar = count_color(&long, HINT_BG.0, HINT_BG.1, HINT_BG.2, 2, None);
        assert!(
            long_bar > short_bar + 5000,
            "长提示没有折行（短提示 {short_bar} 个提示底像素，长提示 {long_bar} 个）"
        );
    });
}

/// 连接的一次只许一个要有出口：主控端子进程收场（好票坏票都算）后，看护
/// 路径放行旗子，并把仍挂着的「已发起」提示清掉；不是那句话的提示不动。
/// 等待用一个一闪而过的真进程（cmd /C exit——本规则的禁令是应用与窗口，
/// 不是这种占位）。跑在界面线程上：等待一个已退出的进程是毫秒级的事。
#[test]
fn the_connect_flight_releases_when_the_controller_child_is_gone() {
    on_ui_thread(|| {
        let (handle, _window) = assist_window();
        let flight = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));

        // 提示还挂着「已发起」：子进程收场 → 旗放行 + 提示清空。
        handle.set_assist_hint(yq_app_desktop::controlled::CONNECT_BUSY_HINT.into());
        let child = std::process::Command::new("cmd")
            .args(["/C", "exit", "0"])
            .spawn()
            .expect("spawn placeholder child");
        yq_app_desktop::controlled::watch_controller_child(
            child,
            handle.clone(),
            std::sync::Arc::clone(&flight),
            yq_app_desktop::controlled::CONNECT_BUSY_HINT,
        );
        assert!(
            !flight.load(std::sync::atomic::Ordering::Acquire),
            "子进程退出了，single-flight 旗还没有放行"
        );
        let hint = handle
            .component()
            .upgrade()
            .expect("window alive")
            .get_assist_hint();
        assert_eq!(hint, "", "「已发起」提示在子进程收场后还在");

        // 别的提示不归这条连接管：旗照常放行，提示原样。
        handle.set_assist_hint("别的提示".into());
        let flight_two = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let child = std::process::Command::new("cmd")
            .args(["/C", "exit", "0"])
            .spawn()
            .expect("spawn placeholder child");
        yq_app_desktop::controlled::watch_controller_child(
            child,
            handle.clone(),
            std::sync::Arc::clone(&flight_two),
            yq_app_desktop::controlled::CONNECT_BUSY_HINT,
        );
        assert!(!flight_two.load(std::sync::atomic::Ordering::Acquire));
        let hint = handle
            .component()
            .upgrade()
            .expect("window alive")
            .get_assist_hint();
        assert_eq!(hint, "别的提示", "看护路径动到了别人的提示");
    });
}

#[test]
fn the_prompt_covers_the_page_and_restores_it() {
    on_ui_thread(|| {
        let (handle, window) = assist_window();
        let page = render(&window);
        handle.set_prompt_text("来源：ab12cd34…ef78\n请求的权限：可控制".into());
        handle.set_trust_offered(true);
        handle.set_prompting(true);
        let prompted = render(&window);
        save("prompt.png", &prompted);
        assert!(
            !buffers_equal(&page, &prompted),
            "prompting 没有改变画面：提示没有盖上"
        );
        // 提示框的白卡片盖在窗口中央（页面底色 #F5F6F8 不是纯白）。
        let whites = count_color_in(
            &prompted,
            (
                WIDTH / 2 - 150,
                WIDTH / 2 + 150,
                HEIGHT / 2 - 100,
                HEIGHT / 2 + 100,
            ),
            (255, 255, 255),
            2,
        );
        assert!(whites > 100, "提示框没有盖在页面中央（白像素 {whites} 个）");
        // 收起后页面恢复原样。
        handle.set_prompting(false);
        let restored = render(&window);
        assert!(
            buffers_equal(&page, &restored),
            "提示收起后页面没有恢复原样"
        );
    });
}

/// 其余状态各留一张快照：设备页（在线 / 被控中）、全部设备的空状态、
/// 设置 › 关于。断言只盯「页面真的画了内容」（有卡片白、与上一状态不同），
/// 细看靠控制器翻 PNG。
#[test]
fn the_device_and_settings_states_render_their_snapshots() {
    on_ui_thread(|| {
        let (handle, window) = assist_window();
        handle.set_page("devices".into());
        handle.set_selected_device("dev-1".into());
        let online = render(&window);
        save("device-online.png", &online);
        // 大卡片是壁纸的纯色占位：在线页的画面上必须有壁纸色。
        let wallpaper = count_color(&online, 0x4C, 0x7B, 0xE5, 2, None);
        assert!(
            wallpaper > 1000,
            "设备页没有画出壁纸占位卡片（{wallpaper} 个）"
        );

        handle.set_devices(sample_devices(true));
        let controlled = render(&window);
        save("device-controlled.png", &controlled);
        assert!(
            !buffers_equal(&online, &controlled),
            "被控中没有替换设备页的顶部（两幅画面相同）"
        );

        handle.set_selected_device(String::new());
        handle.set_devices(Vec::new());
        let empty = render(&window);
        save("devices-empty.png", &empty);
        assert!(!buffers_equal(&online, &empty), "空状态与设备页画面相同");

        handle.set_page("settings".into());
        handle.set_settings_section("about".into());
        let about = render(&window);
        save("settings-about.png", &about);
        // 关于页是一张白卡片：页面区域里必须有成片的白。
        let whites = count_color_in(&about, (0, WIDTH, 48, HEIGHT), (255, 255, 255), 2);
        assert!(
            whites > 1000,
            "设置 › 关于没有画出卡片（白像素 {whites} 个）"
        );
        assert!(!buffers_equal(&empty, &about), "设置页与空状态画面相同");
    });
}

/// 底色本身不该被当成内容：空画面的底就是窗口底色（sanity check，
/// 顺带验证渲染管线是活的）。
#[test]
fn the_window_background_fills_the_frame() {
    on_ui_thread(|| {
        let (_handle, window) = assist_window();
        let image = render(&window);
        let background = count_color(&image, WINDOW_BG.0, WINDOW_BG.1, WINDOW_BG.2, 1, None);
        assert!(
            background > (WIDTH * HEIGHT) as usize / 10,
            "窗口底色没有铺满画面（{background} 个）"
        );
    });
}
