//! 俯视网格图（`ReadQuery::Map` → `map_render`）的判据。
//!
//! # 这组测试要抓的是什么
//!
//! 地图是 AI「自己看着走过去」的唯一入口。它错了不会报错，只会让 AI
//! 走到镜子里的位置、或者对着空气说话。所以每条判据都必须**能区分正反**：
//! 写错了要变红，而不是「跑过了就算」。
//!
//! 三个最要命的点，各有专测：
//! - **Z 轴镜像**（[`z_axis_is_not_mirrored`]）：z 增大必须画得**更靠上**。
//!   少一个减号，整张图南北颠倒，看上去完全正常。
//! - **朝向箭头方向**（[`yaw_arrow_points_the_right_way`]）：yaw=0 指屏幕右、
//!   yaw=90 指屏幕上。反过来就是镜像，AI 会朝反方向走。
//! - **base64 填充**（[`to_base64_matches_known_vector`]）：padding 写错是经典 bug，
//!   `Zg==` 写成 `Zg` 也能"看起来有输出"，但宿主解不出来。

use std::collections::HashMap;
use std::path::PathBuf;

use console_garden::map_render::{
    builtin_scene_map, load_scene_map, render_payload, render_png, summary_line, to_base64,
    MapSource, RenderInput, COLOR_OBSTACLE, COLOR_PLAYER, COLOR_PRESENT, COLOR_WALKABLE,
};
use console_garden::protocol::{
    CharacterState, MapBounds, Posture, PresenceState, SceneSnapshot, Transform, Vec3,
};

// ---------------------------------------------------------------------------
// 测试夹具
// ---------------------------------------------------------------------------

/// 临时数据目录。用 `tempfile`（工程的 dev-dependency），测试结束自动清。
fn temp_dir(tag: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("garden-map-{tag}-"))
        .tempdir()
        .expect("建临时目录")
}

fn transform(x: f64, z: f64, yaw: f64) -> Transform {
    Transform {
        position: Vec3::new(x, 0.0, z),
        yaw,
    }
}

fn character(id: &str, x: f64, z: f64, yaw: f64, present: bool) -> CharacterState {
    CharacterState {
        character_id: id.to_string(),
        present,
        transform: transform(x, z, yaw),
        posture: Posture::Standing,
        seat_id: None,
        playing_reply_id: None,
    }
}

fn snapshot(player_x: f64, player_z: f64, characters: Vec<CharacterState>) -> SceneSnapshot {
    SceneSnapshot {
        scene_seq: 1,
        player: transform(player_x, player_z, 0.0),
        characters,
    }
}

/// 解出来的图：宽高 + 逐像素 RGB。
struct Image {
    width: u32,
    height: u32,
    rgb: Vec<(u8, u8, u8)>,
}

impl Image {
    /// 某颜色的所有像素的 (x, y) 集合。找角色 / 箭头就靠它。
    fn pixels_of(&self, target: (u8, u8, u8)) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        for y in 0..self.height {
            for x in 0..self.width {
                if self.rgb[(y as usize) * (self.width as usize) + x as usize] == target {
                    out.push((x, y));
                }
            }
        }
        out
    }

    /// 只在**内容区**里找某颜色（跳过顶部图例与左侧刻度）。
    ///
    /// ⚠️ 图例的色块用的是语义色本身（图例靠颜色对上图里的东西），所以
    ///    「全图像素」不能直接当「场景像素」用 —— 不排除图例的话，
    ///    找"绿圆在哪"会连图例那块 9×9 一起找到，重心和包围盒全被污染。
    fn scene_pixels_of(&self, target: (u8, u8, u8)) -> Vec<(u32, u32)> {
        let m = console_garden::map_render::CANVAS_MARGIN_PX as u32;
        self.pixels_of(target)
            .into_iter()
            .filter(|(x, y)| *x >= m && *y >= m)
            .collect()
    }

    fn distinct_colors(&self) -> usize {
        let mut set = std::collections::HashSet::new();
        for px in &self.rgb {
            set.insert(*px);
        }
        set.len()
    }
}

/// 用 `png` crate 把渲染结果读回来。
///
/// ⚠️ 这里有意用**解码器**而不是直接用 `Canvas` 内部缓冲：判据要落在
///    「调用方真的能拿到的那些字节」上。只验内存画布的话，PNG 编码那一步
///    错了（比如颜色通道顺序写反、行序反了）测试照样绿。
fn decode(bytes: &[u8]) -> Image {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().expect("PNG 头应能解析");
    let info = reader.info();
    let width = info.width;
    let height = info.height;
    let color = info.color_type;
    assert_eq!(color, png::ColorType::Rgba, "渲染结果应是 RGBA8");
    let size = reader.output_buffer_size().expect("应能算出缓冲大小");
    let mut buf = vec![0u8; size];
    let out = reader.next_frame(&mut buf).expect("PNG 数据应能解码");
    assert_eq!((out.width, out.height), (width, height));
    let mut rgb = Vec::with_capacity((width * height) as usize);
    for px in buf[..(width * height * 4) as usize].chunks_exact(4) {
        rgb.push((px[0], px[1], px[2]));
    }
    Image { width, height, rgb }
}

fn render_with(
    map: &console_garden::map_render::SceneMap,
    snap: &SceneSnapshot,
    presence: &HashMap<String, PresenceState>,
) -> Vec<u8> {
    render_png(&RenderInput {
        map,
        snapshot: snap,
        presence,
    })
    .expect("渲染应成功")
}

/// 给一组像素求「重心」。圆盘比箭头线密得多，所以重心≈圆心。
fn centroid(pixels: &[(u32, u32)]) -> (f64, f64) {
    assert!(!pixels.is_empty(), "没找到目标颜色的像素");
    let sx: f64 = pixels.iter().map(|p| p.0 as f64).sum();
    let sy: f64 = pixels.iter().map(|p| p.1 as f64).sum();
    let n = pixels.len() as f64;
    (sx / n, sy / n)
}

/// **独立推导**的「世界原点 → 像素」位置，只用来定位圆心，不参与任何方向计算。
///
/// 默认画布 1024×1024、留白 40 ⇒ 内容区 944 像素撑满 ±12 米，每米 39.3333px，
/// 世界原点落在画布正中 (512, 512)。
///
/// ⚠️ 为什么测试要自己推一遍而不是问实现要：yaw 那条测的正是"箭头朝哪"，
///    如果连圆心都从被测实现里取，判据就成了自己验自己。这里只用到
///    「原点在正中」和「每米多少像素」两件与朝向无关的事 ——
///    z 轴翻转的正确性由 [`z_axis_is_not_mirrored`] 单独把关。
fn safe_center(x: f64, z: f64) -> (i32, i32) {
    let scale = (1024.0 - 2.0 * console_garden::map_render::CANVAS_MARGIN_PX) / 24.0;
    (
        (512.0 + x * scale).round() as i32,
        (512.0 - z * scale).round() as i32,
    )
}

// ---------------------------------------------------------------------------
// 1. 清单加载
// ---------------------------------------------------------------------------

/// 没有 `scene-map.json` ⇒ 内置默认花园，且内置那份内容符合蓝图要求。
///
/// 反面对照：如果 `load_scene_map` 在文件缺失时返回 `None`/空清单，
/// 或者内置清单少了牌桌座位，这条立刻红。
#[test]
fn builtin_map_is_used_when_file_missing() {
    let dir = temp_dir("missing");
    // 故意不给任何子目录内容：这个目录是空的。
    let map = load_scene_map(dir.path());

    assert_eq!(
        map.source,
        MapSource::Builtin,
        "文件不存在时必须明确标成内置默认，不能靠猜"
    );
    let card_seats = map.card_seats();
    assert_eq!(
        card_seats.len(),
        3,
        "内置花园必须有 3 个牌桌座位，实际 {}：{:?}",
        card_seats.len(),
        card_seats.iter().map(|s| &s.seat_id).collect::<Vec<_>>()
    );
    for id in ["card-seat-1", "card-seat-2", "card-seat-3"] {
        assert!(
            card_seats.iter().any(|s| s.seat_id == id),
            "缺牌桌座位 {id}"
        );
    }
    assert!(
        map.seats.len() >= 5,
        "3 个牌桌座 + 至少 2 个普通座，实际总共 {} 个",
        map.seats.len()
    );
    let normal = map
        .seats
        .iter()
        .filter(|s| s.seat_id.starts_with("bench"))
        .count();
    assert!(normal >= 2, "普通座位至少要 2 个，实际 {normal}");
    assert!(map.obstacles.len() >= 3, "障碍至少 3 块");
    assert!(map.landmarks.len() >= 3, "地标至少 3 个");
    assert!(map.board.is_some(), "内置花园要有画板");

    // 边界按蓝图：±12 米，网格 2 米。
    assert_eq!(
        map.bounds,
        MapBounds {
            min_x: -12.0,
            max_x: 12.0,
            min_z: -12.0,
            max_z: 12.0,
            grid_step_m: 2.0,
        }
    );
    // 地标名是中文（给 summary 用，不上图）。
    assert!(
        map.landmarks.iter().any(|l| l.name == "喷泉"),
        "内置地标应含「喷泉」，实际 {:?}",
        map.landmarks.iter().map(|l| &l.name).collect::<Vec<_>>()
    );
}

/// 坏 JSON ⇒ 回落内置默认，**不 panic**。
#[test]
fn corrupt_scene_map_falls_back_to_builtin() {
    let dir = temp_dir("corrupt");
    std::fs::write(
        dir.path().join("scene-map.json"),
        "{ 这不是 JSON，还少半个括号",
    )
    .expect("写坏 JSON");

    let map = load_scene_map(dir.path());
    assert_eq!(
        map.source,
        MapSource::Builtin,
        "解析失败必须回落内置默认，且打 warn（不静默、不 panic）"
    );
    assert_eq!(map.card_seats().len(), 3, "回落的是完整的内置默认花园");

    // 再补一条：结构上"能解析但用不了"的清单（边界为 0）也得回落。
    std::fs::write(
        dir.path().join("scene-map.json"),
        r#"{"bounds":{"minX":5,"maxX":5,"minZ":-12,"maxZ":12,"gridStepM":2}}"#,
    )
    .expect("写零面积边界");
    let map = load_scene_map(dir.path());
    assert_eq!(
        map.source,
        MapSource::Builtin,
        "零面积的世界边界画不出图，必须回落内置默认"
    );
}

/// 合法且明显不同的清单 ⇒ 用文件里的，`source == File`。
#[test]
fn file_scene_map_overrides_builtin() {
    let dir = temp_dir("file");
    let json = r#"{
        "bounds": { "minX": -100, "maxX": 100, "minZ": -50, "maxZ": 50, "gridStepM": 10 },
        "walkable": [ { "minX": -90, "maxX": 90, "minZ": -45, "maxZ": 45 } ],
        "obstacles": [ { "minX": -5, "maxX": 5, "minZ": -5, "maxZ": 5 } ],
        "landmarks": [ { "name": "远山", "position": { "x": 80, "y": 0, "z": -40 } } ],
        "seats": [
            { "seatId": "card-seat-1", "position": { "x": 1, "y": 0, "z": 1 }, "yaw": 0, "kind": "card_table" },
            { "seatId": "lonely", "position": { "x": 20, "y": 0, "z": 20 }, "yaw": 90, "kind": "normal" }
        ],
        "board": { "minX": 90, "maxX": 95, "minZ": -5, "maxZ": 5 }
    }"#;
    std::fs::write(dir.path().join("scene-map.json"), json).expect("写合法清单");

    let map = load_scene_map(dir.path());
    assert_eq!(map.source, MapSource::File, "合法文件必须被采用");
    assert_eq!(
        map.bounds,
        MapBounds {
            min_x: -100.0,
            max_x: 100.0,
            min_z: -50.0,
            max_z: 50.0,
            grid_step_m: 10.0,
        },
        "边界必须是文件里那份，不是内置的 ±12"
    );
    assert_eq!(map.seats.len(), 2, "座位也来自文件，不是内置的 6 个");
    assert_eq!(map.landmarks.len(), 1);
    assert_eq!(map.landmarks[0].name, "远山");
    // kind 的跨仓契约：Unity 导出写 "card_table"。
    assert_eq!(map.card_seats().len(), 1);
    assert_eq!(map.card_seats()[0].seat_id, "card-seat-1");
}

// ---------------------------------------------------------------------------
// 2. PNG 本身
// ---------------------------------------------------------------------------

/// 输出必须是真 PNG（magic 头）。
#[test]
fn render_png_has_valid_signature() {
    let map = builtin_scene_map();
    let snap = snapshot(0.0, 0.0, vec![]);
    let presence = HashMap::new();
    let bytes = render_with(&map, &snap, &presence);

    let magic = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    assert!(
        bytes.len() > 8,
        "输出太短，不像一张图：{} 字节",
        bytes.len()
    );
    assert_eq!(&bytes[..8], &magic, "PNG magic 头不对");

    // 反向判据：签名字节不能是唯一像 PNG 的地方 —— 至少得能解码。
    decode(&bytes);
}

/// 解回来宽高对、且画上了多种颜色（不是全黑/全空的图）。
#[test]
fn render_png_decodes_with_expected_dimensions() {
    let map = builtin_scene_map();
    // 场景里放点东西：两个角色 + 玩家，保证角色色和玩家色都出现。
    let snap = snapshot(
        0.0,
        -3.0,
        vec![
            character("near", 4.0, 4.0, 0.0, true),
            character("mid", -5.0, 3.0, 90.0, true),
        ],
    );
    let presence = HashMap::new();
    let bytes = render_with(&map, &snap, &presence);
    let img = decode(&bytes);

    // 正方形花园 ⇒ 正方形画布。
    assert_eq!(
        (img.width, img.height),
        (1024, 1024),
        "±12 米的方院子应出 1024x1024"
    );

    let colors = img.distinct_colors();
    assert!(
        colors >= 4,
        "图里只有 {colors} 种颜色，背景/可行走区/障碍/角色没画全"
    );

    // 逐类点名：只数"颜色种类 ≥ 4"会被抗锯齿或网格线凑满，点不出缺了谁。
    let has = |c: (u8, u8, u8)| !img.scene_pixels_of(c).is_empty();
    let rgb = |r: console_garden::map_render::Rgb| (r.0, r.1, r.2);
    assert!(has(rgb(COLOR_WALKABLE)), "可行走区没画上");
    assert!(has(rgb(COLOR_OBSTACLE)), "障碍没画上");
    assert!(has(rgb(COLOR_PRESENT)), "在场角色没画上");
    assert!(has(rgb(COLOR_PLAYER)), "玩家没画上");

    // 不是全黑：至少要有像素亮于 40（深色背景是 0x1a=26）。
    let bright = img
        .rgb
        .iter()
        .filter(|p| p.0 > 40 || p.1 > 40 || p.2 > 40)
        .count();
    assert!(bright > 1000, "亮像素只有 {bright} 个，图基本是空的");
}

// ---------------------------------------------------------------------------
// 3. Z 轴不许镜像（关键）
// ---------------------------------------------------------------------------

/// `z` 越大 ⇒ 屏幕 y 越小（世界 z 向上、屏幕 y 向下，必须翻转）。
///
/// 做法：同一个角色分别放 z=+8 与 z=-8 各渲一次，比绿像素的 y 均值。
///
/// ⚠️ 这条抓的就是「少一个减号」：不翻转时两个位置的 y 关系会反过来，
///    而图本身**看上去毫无异常**（还是那张花园），人眼几乎发现不了。
#[test]
fn z_axis_is_not_mirrored() {
    let map = builtin_scene_map();
    let presence = HashMap::new();

    let render_at = |z: f64| -> Image {
        let snap = snapshot(0.0, 0.0, vec![character("probe", 6.0, z, 0.0, true)]);
        decode(&render_with(&map, &snap, &presence))
    };

    let north = render_at(8.0);
    let south = render_at(-8.0);

    let y_north =
        centroid(&north.scene_pixels_of((COLOR_PRESENT.0, COLOR_PRESENT.1, COLOR_PRESENT.2))).1;
    let y_south =
        centroid(&south.scene_pixels_of((COLOR_PRESENT.0, COLOR_PRESENT.1, COLOR_PRESENT.2))).1;

    assert!(
        y_north < y_south,
        "z=+8 应画在上方（y 更小），实际 z=+8 在 y={y_north:.1}、z=-8 在 y={y_south:.1} —— 图南北颠倒了"
    );
    // 还要有量级：8 米 ≈ 384 像素（±12 米撑 944 像素内容区，每米约 39.3px）。
    // 只断言"小于"的话，两个位置画在同一条线上也能过。
    let span = (y_south - y_north).abs();
    assert!(
        span > 300.0,
        "两个 z 相差 16 米，屏幕 y 只差了 {span:.1} 像素，映射比例不对（应约 630）"
    );

    // 同理，x 轴也要正着：x 越大越靠右（这条防的是"顺手把 x 也翻一下"）。
    let east = decode(&render_with(
        &map,
        &snapshot(0.0, 0.0, vec![character("probe", 8.0, 0.0, 0.0, true)]),
        &presence,
    ));
    let west = decode(&render_with(
        &map,
        &snapshot(0.0, 0.0, vec![character("probe", -8.0, 0.0, 0.0, true)]),
        &presence,
    ));
    let x_east =
        centroid(&east.scene_pixels_of((COLOR_PRESENT.0, COLOR_PRESENT.1, COLOR_PRESENT.2))).0;
    let x_west =
        centroid(&west.scene_pixels_of((COLOR_PRESENT.0, COLOR_PRESENT.1, COLOR_PRESENT.2))).0;
    assert!(
        x_east > x_west,
        "x=+8 应画在右边，实际 x=+8 在 x={x_east:.1}、x=-8 在 x={x_west:.1}"
    );
}

// ---------------------------------------------------------------------------
// 4. 朝向箭头
// ---------------------------------------------------------------------------

/// yaw=0（朝 +X）箭头指屏幕右；yaw=90（朝 +Z）箭头指屏幕上。
///
/// 做法：以**独立推导**的圆心 [`safe_center`] 为基准，看绿像素在四个方向上
/// 各自伸出去多远。圆盘半径 7，箭头伸出 20，所以箭头那个方向会明显更长；
/// 反方向只剩圆盘边缘（≈7px）。
///
/// ⚠️ 不用重心当圆心：箭头会把重心拽向箭头一侧，于是**对侧**的「圆心到圆盘边」
///    反而变大（实测 12.7px 而不是 7px），判据就失真了。
#[test]
fn yaw_arrow_points_the_right_way() {
    let map = builtin_scene_map();
    let presence = HashMap::new();
    let green = (COLOR_PRESENT.0, COLOR_PRESENT.1, COLOR_PRESENT.2);
    let (cx, cy) = safe_center(0.0, 0.0);

    let render_yaw = |yaw: f64| -> Image {
        decode(&render_with(
            &map,
            &snapshot(0.0, 0.0, vec![character("p", 0.0, 0.0, yaw, true)]),
            &presence,
        ))
    };

    // 每个方向伸出去多少像素（相对圆心）。
    let reach = |img: &Image| -> (f64, f64, f64, f64) {
        let px = img.scene_pixels_of(green);
        let right = px.iter().map(|p| p.0).max().unwrap() as f64 - cx as f64;
        let left = cx as f64 - px.iter().map(|p| p.0).min().unwrap() as f64;
        let up = cy as f64 - px.iter().map(|p| p.1).min().unwrap() as f64;
        let down = px.iter().map(|p| p.1).max().unwrap() as f64 - cy as f64;
        (right, left, up, down)
    };

    let (right, left, up, down) = reach(&render_yaw(0.0));
    assert!(
        right > 14.0,
        "yaw=0 应朝 +X（屏幕右）伸出箭头，右侧只伸出 {right:.1}px"
    );
    // 反方向只剩圆盘边缘：不然就是"箭头两边都画了"，方向等于没表达。
    assert!(
        left < 11.0,
        "yaw=0 左侧不该有箭头，却伸出 {left:.1}px（箭头方向反了）"
    );
    // 竖直方向基本对称（圆盘 ±7），箭头不该有竖直分量。
    assert!(
        up < 11.0 && down < 11.0,
        "yaw=0 的箭头不该有竖直分量：上 {up:.1} / 下 {down:.1}"
    );

    let east_img = render_yaw(0.0);
    let (right, left, up, down) = reach(&render_yaw(90.0));
    assert!(
        up > 14.0,
        "yaw=90 应朝 +Z（屏幕**上**，因为 z 轴翻转）伸出箭头，上方只伸出 {up:.1}px —— 若朝下就是又漏了 Z 翻转"
    );
    assert!(
        down < 11.0,
        "yaw=90 下方不该有箭头，却伸出 {down:.1}px（箭头反了）"
    );
    assert!(
        right < 11.0 && left < 11.0,
        "yaw=90 的箭头不该有水平分量：左 {left:.1} / 右 {right:.1}"
    );

    // 两个 yaw 必须真的产生不同的图（防"箭头根本没画"时靠圆盘蒙过去）。
    assert!(
        east_img.rgb != render_yaw(90.0).rgb,
        "yaw=0 和 yaw=90 画出了一模一样的图，箭头等于没画"
    );
}

// ---------------------------------------------------------------------------
// 5. 文字兜底与 base64
// ---------------------------------------------------------------------------

/// `summary_line` 要含玩家坐标（世界坐标）和在场人数。
#[test]
fn summary_line_mentions_player_and_present_count() {
    let map = builtin_scene_map();
    let snap = snapshot(
        3.0,
        -1.5,
        vec![
            character("near", 4.0, 4.0, 0.0, true),
            character("mid", -5.0, 3.0, 90.0, true),
            character("away", 0.0, 5.0, 0.0, false),
        ],
    );
    // 呼叫中的人既不算在场，也不能漏说。
    let mut presence = HashMap::new();
    presence.insert("mid".to_string(), PresenceState::Present);
    presence.insert("near".to_string(), PresenceState::Present);
    presence.insert("away".to_string(), PresenceState::Calling);

    let line = summary_line(&RenderInput {
        map: &map,
        snapshot: &snap,
        presence: &presence,
    });

    assert!(
        line.contains("(3.0,-1.5)"),
        "summary 里要有玩家世界坐标，实际：{line}"
    );
    assert!(line.contains("在场 2 人"), "要报在场人数，实际：{line}");
    assert!(
        line.contains("near") && line.contains("mid"),
        "要报在场的是谁，实际：{line}"
    );
    assert!(
        line.contains("离场") || line.contains("呼叫中"),
        "呼叫中的人要被单独说出来，不能当成不在场混过去，实际：{line}"
    );
    assert!(
        line.contains("1024x1024"),
        "要报分辨率（宿主可能按它做布局），实际：{line}"
    );
    assert!(
        line.contains("X[-12,12]"),
        "要报世界边界，调用方拿它对 moveTo 会不会出界，实际：{line}"
    );
}

/// RFC 4648 标准向量。`Zg==` / `Zm8=` / `Zm9vYg==` 这几个正是 padding 的坑。
#[test]
fn to_base64_matches_known_vector() {
    let cases = [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
    ];
    for (input, expect) in cases {
        let got = to_base64(input.as_bytes());
        assert_eq!(got, expect, "base64({input:?}) 应为 {expect}，实际 {got}");
    }

    // 二进制输入（PNG 是任意字节，不能只测 ASCII）。
    assert_eq!(to_base64(&[0x00]), "AA==");
    assert_eq!(to_base64(&[0xff, 0xff, 0xff]), "////");
    assert_eq!(to_base64(&[0x89, b'P']), "iVA=");
}

/// `render_payload` 三个字段都要对得上协议：base64 可解、mime 是 image/png。
#[test]
fn render_payload_matches_protocol_fields() {
    let map = builtin_scene_map();
    let snap = snapshot(1.0, 2.0, vec![character("near", 3.0, 3.0, 45.0, true)]);
    let presence = HashMap::new();
    let (summary, bounds, image) = render_payload(&RenderInput {
        map: &map,
        snapshot: &snap,
        presence: &presence,
    })
    .expect("渲染 payload 应成功");

    assert_eq!(image.mime_type, "image/png", "跨仓契约要求的 mimeType");
    assert!(!image.data.is_empty(), "image.data 不能为空");
    assert_eq!(bounds, map.bounds, "bounds 要原样带出去");
    assert!(!summary.is_empty());

    // base64 → 字节：解出来必须是 PNG（说明编码没错位）。
    let bytes = base64_decode(&image.data);
    assert_eq!(
        &bytes[..8],
        &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a],
        "render_payload 里的 base64 解出来不是 PNG"
    );
}

/// 测试侧的最小 base64 解码器：**只用来验 `to_base64` 的产物**，
/// 独立于被测实现（不调 `to_base64`，否则就成自己验自己了）。
fn base64_decode(s: &str) -> Vec<u8> {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut bits = 0;
    for b in s.bytes() {
        if b == b'=' || b == b'\n' || b == b'\r' {
            continue;
        }
        let v = T.iter().position(|c| *c == b).expect("非法 base64 字符") as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

/// 极端边界：世界边界反向 / 网格步长为 0 时，渲染要明确报错或安全跳过，
/// 不能 panic，也不能画出一张骗人的图。
#[test]
fn degenerate_bounds_are_rejected() {
    let mut map = builtin_scene_map();
    map.bounds = MapBounds {
        min_x: 5.0,
        max_x: -5.0,
        min_z: -12.0,
        max_z: 12.0,
        grid_step_m: 2.0,
    };
    let snap = snapshot(0.0, 0.0, vec![]);
    let presence = HashMap::new();
    let err = render_png(&RenderInput {
        map: &map,
        snapshot: &snap,
        presence: &presence,
    })
    .expect_err("反向边界必须报错，不能画一张翻转的图");
    assert!(
        err.contains("边界"),
        "错误要说清是边界问题（人话），实际：{err}"
    );

    // 网格步长为 0：不 panic，跳过网格线照画。
    let mut map = builtin_scene_map();
    map.bounds.grid_step_m = 0.0;
    let bytes = render_png(&RenderInput {
        map: &map,
        snapshot: &snap,
        presence: &presence,
    })
    .expect("步长为 0 时应跳过网格继续画，而不是 panic");
    decode(&bytes);
}

/// 长条花园：图不许变形（两轴必须同一比例）。
///
/// 判据：把同一个正方形障碍放在世界 x 方向 10 米宽 ——
/// 世界宽度远大于高度时，如果两轴各按各的铺满画布，方障碍会画成长方形。
#[test]
fn aspect_ratio_is_not_stretched() {
    let mut map = builtin_scene_map();
    map.bounds = MapBounds {
        min_x: -100.0,
        max_x: 100.0,
        min_z: -10.0,
        max_z: 10.0,
        grid_step_m: 10.0,
    };
    map.walkable = vec![console_garden::map_render::Rect::new(
        -100.0, 100.0, -10.0, 10.0,
    )];
    map.obstacles = vec![console_garden::map_render::Rect::new(-5.0, 5.0, -5.0, 5.0)];

    let snap = snapshot(0.0, 0.0, vec![]);
    let presence = HashMap::new();
    let img = decode(&render_with(&map, &snap, &presence));

    let px = img.scene_pixels_of((COLOR_OBSTACLE.0, COLOR_OBSTACLE.1, COLOR_OBSTACLE.2));
    assert!(!px.is_empty(), "障碍没画上");
    let w = px.iter().map(|p| p.0).max().unwrap() - px.iter().map(|p| p.0).min().unwrap();
    let h = px.iter().map(|p| p.1).max().unwrap() - px.iter().map(|p| p.1).min().unwrap();
    // 10×10 米的正方形，画出来必须是正方形（允许 ±2px 的取整差）。
    assert!(
        (w as i64 - h as i64).abs() <= 2,
        "10x10 米的方障碍画成了 {w}x{h} 像素 —— 两轴比例不一致，图被拉伸了"
    );
    // 顺带：画布是宽的（200×20 米），但高度被夹在 512 下限。
    assert_eq!(img.width, 1024);
    assert_eq!(img.height, 512, "高度压在 512 下限，不再继续缩");
}

/// 不在场的人不画、呼叫中的画成空心。
///
/// ⚠️ 为什么这条重要：把离场的人画在图上，AI 会以为他还在旁边，
///    然后对着空气说话；把呼叫中的人画成不在场，玩家和 AI 都会
///    以为没叫到人，于是重复呼叫。
#[test]
fn absent_is_skipped_and_calling_is_drawn_hollow() {
    let map = builtin_scene_map();
    let snap = snapshot(
        0.0,
        0.0,
        vec![
            character("gone", 6.0, 6.0, 0.0, false),
            character("coming", -6.0, -6.0, 0.0, false),
        ],
    );
    let mut presence = HashMap::new();
    presence.insert("gone".to_string(), PresenceState::Absent);
    presence.insert("coming".to_string(), PresenceState::Calling);

    let img = decode(&render_with(&map, &snap, &presence));
    let green = img.scene_pixels_of((COLOR_PRESENT.0, COLOR_PRESENT.1, COLOR_PRESENT.2));
    assert!(green.is_empty(), "离场/呼叫中的人不该被画成实心在场圆");

    let amber = (0xfbu8, 0xbfu8, 0x24u8);
    let away = img.scene_pixels_of(amber);
    assert!(
        !away.is_empty(),
        "呼叫中的角色必须画出来（空心），否则没人知道人在路上"
    );

    // 空心判据：看「小点」与「环」之间的那一圈（距圆心 4px）。
    // ⚠️ 不数全图同色像素：角色 ID 标签也是同一个琥珀色，标签字形一动就把计数
    //    抬高（实测 186 > 153，明明画的是空心）。真正区分空/实心的是这一圈：
    //    环内径 5、中心小点半径 2 ⇒ 距圆心 4px 处必然留空；实心圆这里一定被涂满。
    let (kcx, kcy) = safe_center(-6.0, -6.0);
    let at = |dx: i32, dy: i32| -> (u8, u8, u8) {
        let x = (kcx + dx) as usize;
        let y = (kcy + dy) as usize;
        img.rgb[y * (img.width as usize) + x]
    };
    for (dx, dy) in [(0, -4), (0, 4), (-4, 0), (4, 0)] {
        assert_ne!(
            at(dx, dy),
            amber,
            "距圆心 {:?} 处被涂满，呼叫中画的是实心圆而不是空心环",
            (dx, dy)
        );
    }
    // 中心小点（半径 2）要在：给空心圆一个定位点。
    assert_eq!(at(0, 0), amber, "空心圆中心该留一个 2px 小点做定位");

    // 环本身（外径 7）要画上：四个方向的环上点应是琥珀色。
    for (dx, dy) in [(0, -7), (0, 7), (-7, 0), (7, 0)] {
        assert_eq!(
            at(dx, dy),
            amber,
            "距圆心 {:?} 处没画到环，呼叫中的圈没画上",
            (dx, dy)
        );
    }
}

/// 数据目录是相对路径 / 带空格也要能读 —— 防止路径拼接时把空格或后缀吃掉。
#[test]
fn scene_map_path_handles_odd_names() {
    let dir = temp_dir("odd name");
    let nested = dir.path().join("数据 目录");
    std::fs::create_dir_all(&nested).expect("建子目录");
    std::fs::write(
        nested.join("scene-map.json"),
        r#"{"bounds":{"minX":-1,"maxX":1,"minZ":-1,"maxZ":1,"gridStepM":0.5}}"#,
    )
    .expect("写清单");

    let map = load_scene_map(&nested);
    assert_eq!(map.source, MapSource::File);
    assert_eq!(map.bounds.max_x, 1.0);

    // 空清单（只有 bounds）也要能用：Unity 少导出字段不该让整份作废。
    assert!(map.seats.is_empty());
    assert!(map.obstacles.is_empty());
    let bytes = render_png(&RenderInput {
        map: &map,
        snapshot: &snapshot(0.0, 0.0, vec![]),
        presence: &HashMap::new(),
    })
    .expect("只有边界也能画");
    decode(&bytes);
}

/// 中文字符不能把渲染弄崩（角色 ID / 座位 ID 都可能出现中文）。
#[test]
fn non_ascii_labels_do_not_panic() {
    let map = builtin_scene_map();
    let snap = snapshot(0.0, 0.0, vec![character("小猫猫", 2.0, 2.0, 0.0, true)]);
    let presence = HashMap::new();
    let bytes = render_with(&map, &snap, &presence);
    let img = decode(&bytes);
    assert!(!img
        .scene_pixels_of((COLOR_PRESENT.0, COLOR_PRESENT.1, COLOR_PRESENT.2))
        .is_empty());
    // summary 里保留原文（中文只在文字里出现，图上是问号）。
    let line = summary_line(&RenderInput {
        map: &map,
        snapshot: &snap,
        presence: &presence,
    });
    assert!(line.contains("小猫猫"), "summary 要给出原始 ID：{line}");
}

/// 让 `PathBuf` 的 import 有用（避免 unused warning），同时钉住路径拼接规则。
#[test]
fn scene_map_file_name_is_the_contract() {
    let p: PathBuf = PathBuf::from("x").join(console_garden::map_render::SCENE_MAP_FILE);
    assert_eq!(p.file_name().unwrap(), "scene-map.json");
}
