//! 俯视网格地图：把花园现场渲染成一张 PNG。
//!
//! # 这张图是给谁看的
//!
//! 给 **AI 的眼睛**看，不是给人看的仪表盘。判据很硬：AI 看完这张图要能挑出
//! 一个 `[x, z]` 调 `moveTo`。所以图里必须同时有「**坐标系刻度**」和
//! 「**谁在哪、朝哪**」两件事 —— 只有色块的漂亮平面图对走路没用，
//! 只有数字的文字描述又要求模型自己在脑子里做几何变换（它会做错）。
//!
//! # 三条容易踩死的坑（都在下面的代码里钉住了）
//!
//! 1. **Z 轴翻转**：数学/Unity 里 z 增大是「往前/往上」，屏幕 y 增大是「往下」。
//!    直接 `y = z * scale` 画出来的图，南北颠倒且玩家朝向镜像 ——
//!    表现为「AI 走到镜子里的位置」，而且不报错。见 [`View`] 与
//!    `tests/map_render.rs::z_axis_is_not_mirrored`。
//! 2. **字体栈**：为了 8 个标签拉一套 `rusttype`/`ab_glyph` 不划算，中文点阵字形
//!    更是几百 KB 起。所以自带一张 5×7 点阵表（见 [`GLYPHS`]），只覆盖
//!    ASCII 数字/大写字母和几个符号。**中文一律不上图**：地标名留给人看，
//!    进 `summary` 文本；图上只画图形符号（圆/三角/菱形）+ `L1/L2` 编号。
//!    这么取舍的代价是「图上认不出哪个花坛是东侧花坛」，但那件事
//!    用文字说一句就够，用字形库换来的是几十倍体积和一套不敢动的依赖。
//! 3. **图的尺寸不能由调用方定**：`ReadQuery::Map` 是**无参数**的。
//!    让模型传视窗，等于把「图怎么画」的责任推给它，它一定会传错。

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::protocol::{BoardImage, CharacterState, MapBounds, PresenceState, SceneSnapshot, Vec3};

// ---------------------------------------------------------------------------
// 场景清单
// ---------------------------------------------------------------------------

/// 场景清单文件名。落在 `GARDEN_DATA_DIR` 下。
///
/// ⚠️ 与 Unity 导出的 `scene-map.json` 是**跨仓契约**：字段名（camelCase）
///    和 `seat.kind` 的两个取值（`normal` / `card_table`）写死在这里。
///    改名不会有编译错误，只会让 Unity 那份导出的座位静默消失。
pub const SCENE_MAP_FILE: &str = "scene-map.json";

/// 清单从哪来。排障时必须能一眼分清「画的是真场景还是内置占位」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapSource {
    /// 内置默认花园。没有文件，或文件坏了。
    Builtin,
    /// `scene-map.json` 读成功。
    File,
}

/// 世界坐标下的轴对齐矩形（xz 平面）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rect {
    pub min_x: f64,
    pub max_x: f64,
    pub min_z: f64,
    pub max_z: f64,
}

impl Rect {
    pub const fn new(min_x: f64, max_x: f64, min_z: f64, max_z: f64) -> Self {
        Self {
            min_x,
            max_x,
            min_z,
            max_z,
        }
    }

    fn contains_xz(&self, p: &Vec3) -> bool {
        p.x >= self.min_x && p.x <= self.max_x && p.z >= self.min_z && p.z <= self.max_z
    }

    fn is_sane(&self) -> bool {
        self.max_x > self.min_x && self.max_z > self.min_z
    }
}

/// 地标。**名字是中文，不上图**，只进 `summary`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Landmark {
    pub name: String,
    pub position: Vec3,
}

/// 座位的种类。牌桌要能和普通长椅一眼分开，否则 AI 会往牌桌上坐。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeatKind {
    Normal,
    CardTable,
}

/// 地标的交互站位（2026-12-19 加，来自 `scene-map.json` 的 `spots`）。
///
/// 每个站位都是一次可以直接 `moveTo` 的落点，且**必须落在 NavMesh 可走面内**；
/// `lookAt` 是该站位看向地标本体的注视点。多个站位分布在不同方位，避免两人抢同一个点。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Spot {
    pub spot_id: String,
    pub name: String,
    /// 所属地名（如「鲸鱼水池」），lookAt 直接填它即可。
    pub place: String,
    #[serde(default)]
    pub place_id: String,
    #[serde(default)]
    pub zone_id: String,
    #[serde(default)]
    pub kind: String,
    pub position: Vec3,
    pub look_at: Vec3,
    #[serde(default)]
    pub yaw: f64,
    #[serde(default)]
    pub clearance_m: f64,
}

/// 一个座位。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeatSpot {
    pub seat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub position: Vec3,
    /// 坐下后的朝向（度，绕 Y 轴，与 `Transform::yaw` 同一套约定）。
    pub yaw: f64,
    pub kind: SeatKind,
}

/// 真实花园中的结构化功能区/建筑（用于 2D 沙盘精确还原真实场景）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MapZone {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub rect: Rect,
    /// 可选旋转多边形顶点 `[x, z]`（精绘斜向建筑/水池/花架/影院/温室）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub polygon: Vec<[f64; 2]>,
}

/// 场景清单。渲染只读这一份，不再去猜别的东西。
#[derive(Debug, Clone, PartialEq)]
pub struct SceneMap {
    pub bounds: MapBounds,
    /// 可行走矩形。可以有多个（分区的花园）。
    pub walkable: Vec<Rect>,
    /// 障碍矩形。**在可行走区之上覆盖绘制 = 视觉挖空**，见 [`render_png`] 的说明。
    pub obstacles: Vec<Rect>,
    pub landmarks: Vec<Landmark>,
    pub seats: Vec<SeatSpot>,
    /// 地标交互站位（2026-12-19 加）：每个地标多个方位，全部落在 NavMesh 可走面内。
    pub spots: Vec<Spot>,
    /// 画板所占的矩形（贴在某面「墙」上）。
    pub board: Option<Rect>,
    /// 岛屿外轮廓多边形 `[x, z]`（可选，来自真实 Unity 场景）。
    pub island_polygon: Vec<[f64; 2]>,
    /// 真实可行走外围多边形 `[x, z]`（可选，来自 `Stage2WalkableBoundary`）。
    pub walkable_polygon: Vec<[f64; 2]>,
    /// 建筑与功能区（可选，凉亭/水池/影院/画画台/花架/温室/雕像/开场门）。
    pub zones: Vec<MapZone>,
    /// 石板小路圆点 `[x, z, r]`（可选）。
    pub paths: Vec<[f64; 3]>,
    /// 树木位置 `[x, z, r]`（可选）。
    pub trees: Vec<[f64; 3]>,
    /// 灌木位置 `[x, z, r]`（可选）。
    pub bushes: Vec<[f64; 3]>,
    /// 山石位置 `[x, z, r]`（可选）。
    pub rocks: Vec<[f64; 3]>,
    /// 庭院地灯/路灯 `[x, z]`（可选）。
    pub lights: Vec<[f64; 2]>,
    /// 长椅/斜放木桌的精确四角多边形（可选）。
    pub benches: Vec<Vec<[f64; 2]>>,
    /// Unity NavMesh 真实可走面三角网格（2026-12-19 加，来自
    /// `NavMesh.CalculateTriangulation`）：`vertices` 是 `[x, z]`，`triangles` 是顶点下标三元组。
    /// 这是可走面的正本（带真实的洞），`walkable_polygon` 只是外包粗轮廓。
    pub nav_mesh: Option<NavMesh>,
    pub source: MapSource,
}

/// Unity NavMesh 可走面三角网格（xz 平面）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NavMesh {
    #[serde(default)]
    pub source: String,
    pub vertices: Vec<[f64; 2]>,
    pub triangles: Vec<[usize; 3]>,
}

impl NavMesh {
    /// 一个 xz 点是否落在某个可走三角形内。
    pub fn contains_xz(&self, x: f64, z: f64) -> bool {
        for t in &self.triangles {
            if let (Some(a), Some(b), Some(c)) = (
                self.vertices.get(t[0]),
                self.vertices.get(t[1]),
                self.vertices.get(t[2]),
            ) {
                if point_in_triangle_xz(x, z, a, b, c) {
                    return true;
                }
            }
        }
        false
    }
}

/// 点在 xz 三角形内（含边）。
fn point_in_triangle_xz(x: f64, z: f64, a: &[f64; 2], b: &[f64; 2], c: &[f64; 2]) -> bool {
    let d1 = (x - b[0]) * (a[1] - b[1]) - (a[0] - b[0]) * (z - b[1]);
    let d2 = (x - c[0]) * (b[1] - c[1]) - (b[0] - c[0]) * (z - c[1]);
    let d3 = (x - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (z - a[1]);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(has_neg && has_pos)
}

impl SceneMap {
    /// 按 spotId 或地名找站位（2026-12-19 加）。
    ///
    /// - 传 spotId（如 `pool-03`）：只认精确 id；
    /// - 传地名（如 `鲸鱼水池`）或 zoneId：返回该地名下的全部站位（按 spotId 排序）。
    pub fn find_spots(&self, query: &str) -> Vec<&Spot> {
        let q = query.trim();
        if q.is_empty() {
            return Vec::new();
        }
        if let Some(s) = self.spots.iter().find(|s| s.spot_id.eq_ignore_ascii_case(q)) {
            return vec![s];
        }
        let mut v: Vec<&Spot> = self
            .spots
            .iter()
            .filter(|s| {
                s.place == q
                    || s.zone_id.eq_ignore_ascii_case(q)
                    || s.name == q
                    || s.place_id == q
            })
            .collect();
        v.sort_by(|a, b| a.spot_id.cmp(&b.spot_id));
        v
    }

    pub fn card_seats(&self) -> Vec<&SeatSpot> {
        self.seats
            .iter()
            .filter(|s| s.kind == SeatKind::CardTable)
            .collect()
    }

    /// 某个 xz 点能不能站人。障碍内 ⇒ 不能。
    ///
    /// ⚠️ 只判矩形，不判「在不在可行走区里」：可行走区是活动范围，
    ///    出界由 `bounds` 判。两件事分开判，报错信息才能说清是哪种越界。
    pub fn is_obstructed(&self, p: &Vec3) -> bool {
        self.obstacles.iter().any(|r| r.contains_xz(p))
    }
}

/// `scene-map.json` 的磁盘形态。
///
/// ⚠️ 单独一个类型，不让 [`SceneMap`] 直接 `Deserialize`：`source` 是
///    「怎么来的」而不是场景内容，写进文件里毫无意义（还会被 Unity 导出覆盖成空）。
///    用 `#[serde(default)]` 容忍 Unity 少给字段 —— 少一个花坛图还是能画，
///    整份回落内置默认反而把真实边界也丢了。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SceneMapDoc {
    bounds: MapBounds,
    #[serde(default)]
    walkable: Vec<Rect>,
    #[serde(default)]
    obstacles: Vec<Rect>,
    #[serde(default)]
    landmarks: Vec<Landmark>,
    #[serde(default)]
    seats: Vec<SeatSpot>,
    #[serde(default)]
    spots: Vec<Spot>,
    #[serde(default)]
    board: Option<Rect>,
    #[serde(default)]
    island_polygon: Vec<[f64; 2]>,
    #[serde(default)]
    walkable_polygon: Vec<[f64; 2]>,
    #[serde(default)]
    zones: Vec<MapZone>,
    #[serde(default)]
    paths: Vec<[f64; 3]>,
    #[serde(default)]
    trees: Vec<[f64; 3]>,
    #[serde(default)]
    bushes: Vec<[f64; 3]>,
    #[serde(default)]
    rocks: Vec<[f64; 3]>,
    #[serde(default)]
    lights: Vec<[f64; 2]>,
    #[serde(default)]
    benches: Vec<Vec<[f64; 2]>>,
    #[serde(default)]
    nav_mesh: Option<NavMesh>,
}

impl SceneMapDoc {
    /// 结构上「能用吗」。
    ///
    /// ⚠️ 只查会导致**画不出来或画反**的项：边界有没有正面积、网格步长
    ///    能不能当除数、矩形有没有正面积。少几个座位不拦 —— 那种情况
    ///    照画，画出来缺个椅子比整份回落更容易被发现。
    fn validate(&self) -> Result<(), String> {
        let b = &self.bounds;
        if !(b.max_x > b.min_x && b.max_z > b.min_z) {
            return Err(format!(
                "世界边界不合法：X[{},{}] Z[{},{}]",
                b.min_x, b.max_x, b.min_z, b.max_z
            ));
        }
        // ⚠️ 先判有限性再判大小：`!(step > 0.0)` 对 NaN 也为真，但读代码的人
        //    得想两秒才知道这里连 NaN 一起拦了。写开是给下一个改这行的人看的。
        if !b.grid_step_m.is_finite() || b.grid_step_m <= 0.0 {
            return Err(format!("gridStepM 必须是正数，实际 {}", b.grid_step_m));
        }
        for (i, r) in self.walkable.iter().enumerate() {
            if !r.is_sane() {
                return Err(format!("第 {i} 个可行走矩形面积为 0 或反向"));
            }
        }
        for (i, r) in self.obstacles.iter().enumerate() {
            if !r.is_sane() {
                return Err(format!("第 {i} 个障碍矩形面积为 0 或反向"));
            }
        }
        Ok(())
    }
}

/// 内置默认花园。
///
/// ⚠️ 这份数据是**与 Unity 导出对齐的起点**，改动前先看一眼 `scene-map.json`
///    的契约注释。布局刻意保持「玩家从门口进来能看见喷泉、牌桌在北侧、
///    画板在东墙」这种真实感，因为 AI 会拿它来描述"我现在在哪儿"，
///    一张随手糊的示意图会让它说出明显不对的空间关系。
pub fn builtin_scene_map() -> SceneMap {
    SceneMap {
        bounds: MapBounds {
            min_x: -12.0,
            max_x: 12.0,
            min_z: -12.0,
            max_z: 12.0,
            grid_step_m: 2.0,
        },
        // 留 1 米边距的整块活动范围。障碍不从这里减掉，靠绘制时覆盖
        // （见 render_png 里的绘制顺序），这样 `walkable` 保持"整块区域"
        // 的语义，给 `moveTo` 做边界判定时不用先做布尔减法。
        walkable: vec![Rect::new(-11.0, 11.0, -11.0, 11.0)],
        obstacles: vec![
            // 中央喷泉 4×4
            Rect::new(-2.0, 2.0, -2.0, 2.0),
            // 东侧花坛 3×2
            Rect::new(6.0, 9.0, -6.0, -4.0),
            // 西侧花坛 3×2
            Rect::new(-9.0, -6.0, -6.0, -4.0),
            // 西北角亭子的柱廊范围 3×3
            Rect::new(-10.0, -7.0, 6.0, 9.0),
        ],
        landmarks: vec![
            Landmark {
                name: "喷泉".to_string(),
                position: Vec3::new(0.0, 0.0, 0.0),
            },
            Landmark {
                name: "东侧花坛".to_string(),
                position: Vec3::new(7.5, 0.0, -5.0),
            },
            Landmark {
                name: "西侧花坛".to_string(),
                position: Vec3::new(-7.5, 0.0, -5.0),
            },
            Landmark {
                name: "西侧亭子".to_string(),
                position: Vec3::new(-8.5, 0.0, 7.5),
            },
            Landmark {
                name: "东墙画板".to_string(),
                position: Vec3::new(11.4, 0.0, 0.0),
            },
        ],
        seats: vec![
            // 斗地主牌桌：桌子中心 (0, 6)，三家围着它近似三角分布。
            // yaw 都朝桌心，坐下就是互相能看见的姿势。
            SeatSpot {
                seat_id: "card-seat-1".to_string(),
                name: None,
                position: Vec3::new(-1.4, 0.0, 5.1),
                yaw: 32.7,
                kind: SeatKind::CardTable,
            },
            SeatSpot {
                seat_id: "card-seat-2".to_string(),
                name: None,
                position: Vec3::new(1.4, 0.0, 5.1),
                yaw: 147.3,
                kind: SeatKind::CardTable,
            },
            SeatSpot {
                seat_id: "card-seat-3".to_string(),
                name: None,
                position: Vec3::new(0.0, 0.0, 7.8),
                yaw: 270.0,
                kind: SeatKind::CardTable,
            },
            // 普通座位：南侧两张长椅 + 亭子下一张。
            SeatSpot {
                seat_id: "bench-south-1".to_string(),
                name: None,
                position: Vec3::new(-4.5, 0.0, -8.5),
                yaw: 0.0,
                kind: SeatKind::Normal,
            },
            SeatSpot {
                seat_id: "bench-south-2".to_string(),
                name: None,
                position: Vec3::new(4.5, 0.0, -8.5),
                yaw: 0.0,
                kind: SeatKind::Normal,
            },
            SeatSpot {
                seat_id: "bench-pavilion".to_string(),
                name: None,
                position: Vec3::new(-8.5, 0.0, 5.2),
                yaw: 90.0,
                kind: SeatKind::Normal,
            },
        ],
        // 内置默认花园没有真实地标站位（真实场景才导出 spots）。
        spots: Vec::new(),
        // 东墙贴一块竖长画板。
        board: Some(Rect::new(11.0, 11.8, -2.5, 2.5)),
        island_polygon: Vec::new(),
        walkable_polygon: Vec::new(),
        zones: Vec::new(),
        paths: Vec::new(),
        trees: Vec::new(),
        bushes: Vec::new(),
        rocks: Vec::new(),
        lights: Vec::new(),
        benches: Vec::new(),
        nav_mesh: None,
        source: MapSource::Builtin,
    }
}

/// 从 `data_dir/scene-map.json` 读场景清单；**读不到或读坏了都回落内置默认**。
///
/// ⚠️ 不 panic、也不静默：坏文件只打一条 `warn`（说清回落到内置）。
///    理由是这个函数会跑在「读地图」这条热路径上，而读地图本身是给 AI
///    看现场的辅助动作 —— 为了一个坏 JSON 把整条链路打崩，等于让
///    一张示意图的错字把花园弄成不能用的东西。
pub fn load_scene_map(data_dir: &Path) -> SceneMap {
    let mut path = data_dir.join(SCENE_MAP_FILE);
    if !path.exists() {
        // 回落查 DLC 根目录（仅当上级存在 extension.json 时，避免单测 temp_dir 误命中）
        if let Some(parent) = data_dir.parent() {
            let bundled = parent.join(SCENE_MAP_FILE);
            if parent.join("extension.json").exists() && bundled.exists() {
                path = bundled;
            }
        }
    }
    if !path.exists() {
        // 文件不存在是**正常**情况（Unity 还没导出过），不是错误，不告警。
        return builtin_scene_map();
    }
    match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<SceneMapDoc>(&text) {
            Ok(doc) => match doc.validate() {
                Ok(()) => SceneMap {
                    bounds: doc.bounds,
                    walkable: doc.walkable,
                    obstacles: doc.obstacles,
                    landmarks: doc.landmarks,
                    seats: doc.seats,
                    spots: doc.spots,
                    board: doc.board,
                    island_polygon: doc.island_polygon,
                    walkable_polygon: doc.walkable_polygon,
                    zones: doc.zones,
                    paths: doc.paths,
                    trees: doc.trees,
                    bushes: doc.bushes,
                    rocks: doc.rocks,
                    lights: doc.lights,
                    benches: doc.benches,
                    nav_mesh: doc.nav_mesh,
                    source: MapSource::File,
                },
                Err(why) => {
                    tracing::warn!(
                        "场景清单 {} 内容不可用（{why}），回落到内置默认花园",
                        path.display()
                    );
                    builtin_scene_map()
                }
            },
            Err(e) => {
                tracing::warn!(
                    "场景清单 {} 解析失败（{e}），回落到内置默认花园",
                    path.display()
                );
                builtin_scene_map()
            }
        },
        Err(e) => {
            tracing::warn!(
                "场景清单 {} 读不出来（{e}），回落到内置默认花园",
                path.display()
            );
            builtin_scene_map()
        }
    }
}

/// 按环境变量 `GARDEN_DATA_DIR` 找清单。
///
/// ⚠️ 这里没有复用 `lib.rs` 的 `env_path`：那个是私有 fn，本轮不许改 `lib.rs`。
///    取值规则（`trim` + 空串当没给）与它保持一致，免得两处对同一环境变量
///    给出不同判断。要不要抽成一处，等 `lib.rs` 那边统一收口再说。
pub fn load_scene_map_from_env() -> SceneMap {
    let dir = std::env::var("GARDEN_DATA_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from);
    match dir {
        Some(d) => load_scene_map(&d),
        // 没有 GARDEN_DATA_DIR ⇒ 无从找文件，直说内置。
        None => builtin_scene_map(),
    }
}

// ---------------------------------------------------------------------------
// 渲染输入
// ---------------------------------------------------------------------------

/// 渲染一次地图需要的全部输入。
///
/// ⚠️ `presence` 用 [`PresenceState`] 三态而不是 `bool`：地图是**唯一**
///    能让 AI 看见「我呼叫的人正在路上」的地方。只认布尔的话，
///    `calling` 会被画成"不在场"，玩家和 AI 都会以为没叫到人，于是重复呼叫。
///    三态在 `protocol.rs` 已经有了，不要再造一套 Bool 版本。
pub struct RenderInput<'a> {
    pub map: &'a SceneMap,
    pub snapshot: &'a SceneSnapshot,
    /// 每个角色当前的进场态。没在里面的按 `CharacterState::present` 判。
    pub presence: &'a HashMap<String, PresenceState>,
}

/// `scene.present`（`HashMap<String, bool>`）→ 三态表。
///
/// `true` 就是 `Present`，`false` 是 `Absent`。呼叫中的态只有呼叫流程知道，
/// 由它自己往表里塞 `Calling`，这里不猜。
pub fn presence_from_bools(present: &HashMap<String, bool>) -> HashMap<String, PresenceState> {
    present
        .iter()
        .map(|(id, on)| {
            let state = if *on {
                PresenceState::Present
            } else {
                PresenceState::Absent
            };
            (id.clone(), state)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 颜色与画布
// ---------------------------------------------------------------------------

/// 一个不透明颜色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

// 调色板。数值写死在这里，测试与图例都引用同一份常量（别处不要重复字面量）。
pub const COLOR_BACKGROUND: Rgb = Rgb(0x1a, 0x1f, 0x24);
pub const COLOR_WALKABLE: Rgb = Rgb(0x2d, 0x4a, 0x33);
pub const COLOR_OBSTACLE: Rgb = Rgb(0x3a, 0x3a, 0x3a);
pub const COLOR_BOARD: Rgb = Rgb(0x5a, 0x4a, 0x3a);
pub const COLOR_GRID: Rgb = Rgb(0x2a, 0x30, 0x38);
pub const COLOR_GRID_MAJOR: Rgb = Rgb(0x36, 0x41, 0x50);
pub const COLOR_BORDER: Rgb = Rgb(0x4a, 0x55, 0x68);
pub const COLOR_PRESENT: Rgb = Rgb(0x4a, 0xde, 0x80);
pub const COLOR_AWAY: Rgb = Rgb(0xfb, 0xbf, 0x24);
pub const COLOR_PLAYER: Rgb = Rgb(0x60, 0xa5, 0xfa);
pub const COLOR_LABEL: Rgb = Rgb(0xcb, 0xd5, 0xe1);
pub const COLOR_SEAT: Rgb = Rgb(0x9c, 0xa3, 0xaf);
pub const COLOR_LANDMARK: Rgb = Rgb(0xd8, 0xb4, 0xfe);
/// 真实花园的岛屿外形（在背景之上、可行走区之下的底色）。
pub const COLOR_ISLAND: Rgb = Rgb(0x1e, 0x2b, 0x23);
/// 建筑分区（凉亭/水池/温室/影院等）的填充色。
pub const COLOR_ZONE: Rgb = Rgb(0x3c, 0x4a, 0x45);
/// 建筑分区轮廓色。
pub const COLOR_ZONE_LINE: Rgb = Rgb(0x6b, 0x8a, 0x9c);
/// 石板路圆点。
pub const COLOR_PATH: Rgb = Rgb(0x9a, 0x92, 0x80);
/// 树木/灌木/石头（植被区）。用单独的像素级颜色区分，避免与可行走区混。
pub const COLOR_VEGETATION: Rgb = Rgb(0x22, 0x5c, 0x36);
/// 长椅（斜放的木椅）轮廓。
pub const COLOR_BENCH: Rgb = Rgb(0x8a, 0x6a, 0x4a);
/// 地灯光点。
pub const COLOR_LIGHT: Rgb = Rgb(0xe8, 0xd8, 0x7a);
/// 地标交互站位（spots）。
pub const COLOR_SPOT: Rgb = Rgb(0x38, 0xbd, 0xf8);

/// 色块画布。RGBA8，行优先。
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pixels: Vec<u8>,
}

impl Canvas {
    pub fn new(width: u32, height: u32, background: Rgb) -> Self {
        let mut pixels = vec![0u8; width as usize * height as usize * 4];
        for px in pixels.chunks_exact_mut(4) {
            px[0] = background.0;
            px[1] = background.1;
            px[2] = background.2;
            px[3] = 0xff;
        }
        Self {
            width,
            height,
            pixels,
        }
    }

    /// 读一个像素。测试与排障用（判据要能问到「这个点到底画成了什么」）。
    pub fn pixel(&self, x: u32, y: u32) -> Option<Rgb> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let i = (y as usize * self.width as usize + x as usize) * 4;
        Some(Rgb(self.pixels[i], self.pixels[i + 1], self.pixels[i + 2]))
    }

    fn set(&mut self, x: i32, y: i32, c: Rgb) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let i = (y as usize * self.width as usize + x as usize) * 4;
        self.pixels[i] = c.0;
        self.pixels[i + 1] = c.1;
        self.pixels[i + 2] = c.2;
        self.pixels[i + 3] = 0xff;
    }

    /// 填充矩形，坐标含两端，越界自动裁掉。
    pub fn fill(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: Rgb) {
        let (x0, x1) = (x0.min(x1), x0.max(x1));
        let (y0, y1) = (y0.min(y1), y0.max(y1));
        for y in y0..=y1 {
            for x in x0..=x1 {
                self.set(x, y, c);
            }
        }
    }

    /// Bresenham 直线。箭头和网格线都用它，避免逐点算斜率时的取整抖动。
    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: Rgb) {
        let dx = (x1 - x0).abs();
        let dy = -(y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let (mut x, mut y) = (x0, y0);
        loop {
            self.set(x, y, c);
            if x == x1 && y == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }

    /// 实心圆。
    pub fn disc(&mut self, cx: i32, cy: i32, r: i32, c: Rgb) {
        if r <= 0 {
            self.set(cx, cy, c);
            return;
        }
        for dy in -r..=r {
            for dx in -r..=r {
                if dx * dx + dy * dy <= r * r {
                    self.set(cx + dx, cy + dy, c);
                }
            }
        }
    }

    /// 空心圆（环）。`thickness` 是环宽。
    pub fn ring(&mut self, cx: i32, cy: i32, r: i32, thickness: i32, c: Rgb) {
        let inner = (r - thickness.max(1)).max(0);
        for dy in -r..=r {
            for dx in -r..=r {
                let d = dx * dx + dy * dy;
                if d <= r * r && d >= inner * inner {
                    self.set(cx + dx, cy + dy, c);
                }
            }
        }
    }

    /// 实心三角形（顶点两两连线，用重心判据扫包围盒）。
    pub fn triangle(&mut self, p0: (i32, i32), p1: (i32, i32), p2: (i32, i32), c: Rgb) {
        let min_x = p0.0.min(p1.0).min(p2.0);
        let max_x = p0.0.max(p1.0).max(p2.0);
        let min_y = p0.1.min(p1.1).min(p2.1);
        let max_y = p0.1.max(p1.1).max(p2.1);
        let sign = |a: (i32, i32), b: (i32, i32), p: (i32, i32)| -> i64 {
            (a.0 as i64 - p.0 as i64) * (b.1 as i64 - p.1 as i64)
                - (b.0 as i64 - p.0 as i64) * (a.1 as i64 - p.1 as i64)
        };
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let p = (x, y);
                let d1 = sign(p0, p1, p);
                let d2 = sign(p1, p2, p);
                let d3 = sign(p2, p0, p);
                let has_neg = d1 < 0 || d2 < 0 || d3 < 0;
                let has_pos = d1 > 0 || d2 > 0 || d3 > 0;
                if !(has_neg && has_pos) {
                    self.set(x, y, c);
                }
            }
        }
    }

    /// 实心多边形（偶奇规则扫描线填充）。顶点按顺时针或逆时针给都行。
    ///
    /// 用于把真实花园的 `walkablePolygon` / `islandPolygon` / `zones[].polygon` 画出来 ——
    /// 这些不是轴对齐矩形，硬套 `fill` 会画错形状。
    pub fn fill_polygon(&mut self, pts: &[(i32, i32)], c: Rgb) {
        if pts.len() < 3 {
            return;
        }
        let min_y = pts.iter().map(|p| p.1).min().unwrap_or(0);
        let max_y = pts.iter().map(|p| p.1).max().unwrap_or(0);
        let n = pts.len();
        for y in min_y..=max_y {
            // 扫描线与每条边的交点（用半开区间避免顶点重复计数）。
            let mut xs: Vec<f64> = Vec::new();
            for i in 0..n {
                let (x0, y0) = (pts[i].0 as f64, pts[i].1 as f64);
                let (x1, y1) = (pts[(i + 1) % n].0 as f64, pts[(i + 1) % n].1 as f64);
                let yf = y as f64;
                if (y0 <= yf && y1 > yf) || (y1 <= yf && y0 > yf) {
                    let t = (yf - y0) / (y1 - y0);
                    xs.push(x0 + t * (x1 - x0));
                }
            }
            xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let mut k = 0;
            while k + 1 < xs.len() {
                let xa = xs[k].ceil() as i32;
                let xb = xs[k + 1].floor() as i32;
                for x in xa..=xb {
                    self.set(x, y, c);
                }
                k += 2;
            }
        }
    }

    /// 画多边形轮廓线（不填充）。
    pub fn stroke_polygon(&mut self, pts: &[(i32, i32)], c: Rgb) {
        if pts.len() < 2 {
            return;
        }
        for i in 0..pts.len() {
            let a = pts[i];
            let b = pts[(i + 1) % pts.len()];
            self.line(a.0, a.1, b.0, b.1, c);
        }
    }

    /// 编码成 PNG 字节。
    ///
    /// ⚠️ 用 `png` crate 而不是手搓：手写 PNG 要自己实现 deflate + CRC32 + 分块，
    ///    出错的表现是「图打不开」而不是「编译失败」，最难查。
    pub fn to_png(&self) -> Result<Vec<u8>, String> {
        let mut out: Vec<u8> = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder
                .write_header()
                .map_err(|e| format!("PNG 头写失败：{e}"))?;
            writer
                .write_image_data(&self.pixels)
                .map_err(|e| format!("PNG 像素数据写失败：{e}"))?;
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// 5×7 点阵字体
// ---------------------------------------------------------------------------

/// 最小 5×7 点阵字表。每行取低 5 bit（左到右是 bit4..bit0），7 行自上而下。
///
/// ⚠️ 只有数字、大写字母和几个符号，**故意的**：完整 ASCII 用不上，
///    中日韩更不可能塞进来（一套中文点阵动辄几百 KB，还要处理字形回退）。
///    图上凡是需要中文的地方，一律换成「符号 + 编号」，中文名字走 `summary`。
///    `?` 是给 [`ascii_label`] 兜底用的：未收录字符画成问号，
///    比让它静默消失更容易发现「标签里混进了中文」。
pub const GLYPHS: &[(char, [u8; 7])] = &[
    (' ', [0, 0, 0, 0, 0, 0, 0]),
    (
        '0',
        [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
    ),
    (
        '1',
        [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
    ),
    (
        '2',
        [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
        ],
    ),
    (
        '3',
        [
            0b11111, 0b00010, 0b00100, 0b00010, 0b00001, 0b10001, 0b01110,
        ],
    ),
    (
        '4',
        [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
    ),
    (
        '5',
        [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
    ),
    (
        '6',
        [
            0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
    ),
    (
        '7',
        [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
    ),
    (
        '8',
        [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
    ),
    (
        '9',
        [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
    ),
    (
        'A',
        [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
    ),
    (
        'B',
        [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110,
        ],
    ),
    (
        'C',
        [
            0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
    ),
    (
        'D',
        [
            0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100,
        ],
    ),
    (
        'E',
        [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
    ),
    (
        'F',
        [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
    ),
    (
        'G',
        [
            0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01111,
        ],
    ),
    (
        'H',
        [
            0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
    ),
    (
        'I',
        [
            0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
    ),
    (
        'J',
        [
            0b00111, 0b00010, 0b00010, 0b00010, 0b00010, 0b10010, 0b01100,
        ],
    ),
    (
        'K',
        [
            0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001,
        ],
    ),
    (
        'L',
        [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
    ),
    (
        'M',
        [
            0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
        ],
    ),
    (
        'N',
        [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
    ),
    (
        'O',
        [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
    ),
    (
        'P',
        [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
    ),
    (
        'Q',
        [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101,
        ],
    ),
    (
        'R',
        [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
    ),
    (
        'S',
        [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
    ),
    (
        'T',
        [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
    ),
    (
        'U',
        [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
    ),
    (
        'V',
        [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100,
        ],
    ),
    (
        'W',
        [
            0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001,
        ],
    ),
    (
        'X',
        [
            0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001,
        ],
    ),
    (
        'Y',
        [
            0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
    ),
    (
        'Z',
        [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111,
        ],
    ),
    (
        '-',
        [
            0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000,
        ],
    ),
    (
        '.',
        [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100,
        ],
    ),
    (
        ':',
        [
            0b00000, 0b01100, 0b01100, 0b00000, 0b01100, 0b01100, 0b00000,
        ],
    ),
    (
        '/',
        [
            0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000,
        ],
    ),
    (
        '(',
        [
            0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010,
        ],
    ),
    (
        ')',
        [
            0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000,
        ],
    ),
    (
        '?',
        [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b00000, 0b00100,
        ],
    ),
];

fn glyph_for(ch: char) -> Option<[u8; 7]> {
    let up = ch.to_ascii_uppercase();
    GLYPHS.iter().find(|(c, _)| *c == up).map(|(_, g)| *g)
}

/// 画一段文字。字符按 5×7 点阵逐点放大 `scale` 倍。
///
/// 未收录字符画 `?`（不跳过）：标签里混进中文时，图上出现一串问号
/// 比标签静默变短更容易被发现。
pub fn draw_text(canvas: &mut Canvas, x: i32, y: i32, text: &str, scale: i32, color: Rgb) {
    let scale = scale.max(1);
    let mut pen = x;
    for ch in text.chars() {
        let glyph = glyph_for(ch).unwrap_or_else(|| glyph_for('?').expect("字表里有 ?"));
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if bits & (1 << (4 - col)) != 0 {
                    let px = pen + col * scale;
                    let py = y + row as i32 * scale;
                    canvas.fill(px, py, px + scale - 1, py + scale - 1, color);
                }
            }
        }
        pen += 6 * scale;
    }
}

/// 一段文字画出来多宽（像素）。居中排标签时要用。
pub fn text_width(text: &str, scale: i32) -> i32 {
    let n = text.chars().count() as i32;
    if n == 0 {
        0
    } else {
        n * 6 * scale.max(1) - scale.max(1)
    }
}

/// 把任意标签压成可画的 ASCII：非 ASCII 换成 `?`，并截断到 `max_chars`。
///
/// ⚠️ 角色 ID 理论上可能是中文（配置写错/人多语言），但字表画不了。
///    截断而不是换行：椭圆标签框里塞两行会压住相邻的角色。
fn ascii_label(text: &str, max_chars: usize) -> String {
    text.chars()
        .map(|c| if c.is_ascii() { c } else { '?' })
        .take(max_chars)
        .collect()
}

// ---------------------------------------------------------------------------
// 世界 → 屏幕
// ---------------------------------------------------------------------------

/// 画布留白：给刻度数字和图例。
///
/// ⚠️ 这条边距是**对外可见的约定**，不只是内部数值：内容区（真正画世界的那块）
///    永远从 `(CANVAS_MARGIN_PX, CANVAS_MARGIN_PX)` 开始。测试要按颜色找像素
///    （「那个角色画在哪」）时必须**先在内容区里找**，否则会撞上顶部图例里
///    同样颜色的图例方块 —— 图例用的是语义色本身，那是刻意的（图例要靠颜色
///    对上图上的东西），代价就是"全图像素"不能直接当"场景像素"用。
pub const CANVAS_MARGIN_PX: f64 = 40.0;

const MARGIN_PX: f64 = CANVAS_MARGIN_PX;
/// 默认最长边。正方形花园（±12 米）出来就是 1024×1024。
const DEFAULT_LONG_SIDE_PX: u32 = 1024;
/// 夹取下限：再小刻度和标签就糊在一起了。
const MIN_SIDE_PX: u32 = 512;
/// 夹取上限：再大对识图没增益，只是白烧 base64 体积。
const MAX_SIDE_PX: u32 = 1536;

fn clamp_side(v: f64) -> u32 {
    let r = v.round();
    if !r.is_finite() || r < MIN_SIDE_PX as f64 {
        MIN_SIDE_PX
    } else if r > MAX_SIDE_PX as f64 {
        MAX_SIDE_PX
    } else {
        r as u32
    }
}

/// 按 bounds 的长宽比算画布尺寸。
///
/// 最长边固定 1024，另一边按比例缩，夹在 512..1536 之间。
/// ⚠️ 长条花园（比如 100×20）缩出来的短边会低于 512，被夹住 ——
///    代价是那片方向留白变多（图不会变形），换来的是刻度数字还读得出来。
///    让图变形（两轴不同缩放）是**不能**接受的：AI 会照着比例判断距离，
///    变形等于给它一把错尺子。
pub fn canvas_size(bounds: &MapBounds) -> (u32, u32) {
    let w = (bounds.max_x - bounds.min_x).abs().max(1e-6);
    let h = (bounds.max_z - bounds.min_z).abs().max(1e-6);
    let long = DEFAULT_LONG_SIDE_PX as f64;
    if w >= h {
        (clamp_side(long), clamp_side(long * h / w))
    } else {
        (clamp_side(long * w / h), clamp_side(long))
    }
}

/// 世界坐标 ↔ 屏幕像素的等比映射。
///
/// ```text
/// 屏幕 x = ox + world_x * scale
/// 屏幕 y = oy - world_z * scale     ← ⚠️ 这个减号就是 Z 轴翻转
/// ```
///
/// ⚠️ 少了这个减号会发生什么：z 越大画得越靠下，于是「北边的牌桌」出现在
///    图的南边，角色朝向也整体镜像。图**看上去完全正常**（还是那张花园），
///    只是左右/上下反了，人眼不细看根本发现不了，AI 会照着走错方向。
///    反向判据见 `tests/map_render.rs::z_axis_is_not_mirrored`。
struct View {
    scale: f64,
    ox: f64,
    oy: f64,
    /// 内容区（去掉留白后）的屏幕矩形：x0, y0, x1, y1。
    content: (i32, i32, i32, i32),
    /// 真实 Unity 地图投影（与前端 GardenCanvas2D 的 `isRealUnity` 一致）：
    /// `sx = 屏幕中心x - (wx - midX)*scale`、`sy = 屏幕中心y + (wz - midZ)*scale`。
    /// 内置默认花园保持老的 `x 右 / z 上` 约定。
    real_unity: bool,
    mid_x: f64,
    mid_z: f64,
    screen_cx: f64,
    screen_cy: f64,
}

impl View {
    /// `real_unity = true` 时用前端的真实地图投影（X 翻转、Z 不翻）。
    fn new_with(bounds: &MapBounds, width: u32, height: u32, real_unity: bool) -> Self {
        let cw = (width as f64 - 2.0 * MARGIN_PX).max(8.0);
        let ch = (height as f64 - 2.0 * MARGIN_PX).max(8.0);
        let world_w = (bounds.max_x - bounds.min_x).max(1e-6);
        let world_h = (bounds.max_z - bounds.min_z).max(1e-6);
        // 两个方向取同一个 scale —— 等比，绝不各轴独立缩放。
        let scale = (cw / world_w).min(ch / world_h);
        let mid_x = (bounds.min_x + bounds.max_x) / 2.0;
        let mid_z = (bounds.min_z + bounds.max_z) / 2.0;
        let ox = width as f64 / 2.0 - mid_x * scale;
        let oy = height as f64 / 2.0 + mid_z * scale;
        let view = Self {
            scale,
            ox,
            oy,
            content: (0, 0, 0, 0),
            real_unity,
            mid_x,
            mid_z,
            screen_cx: width as f64 / 2.0,
            screen_cy: height as f64 / 2.0,
        };
        let (x0, y0) = view.px(bounds.min_x, bounds.max_z);
        let (x1, y1) = view.px(bounds.max_x, bounds.min_z);
        Self {
            content: (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)),
            ..view
        }
    }

    fn px(&self, x: f64, z: f64) -> (i32, i32) {
        if self.real_unity {
            (
                (self.screen_cx - (x - self.mid_x) * self.scale).round() as i32,
                (self.screen_cy + (z - self.mid_z) * self.scale).round() as i32,
            )
        } else {
            (
                (self.ox + x * self.scale).round() as i32,
                (self.oy - z * self.scale).round() as i32,
            )
        }
    }

    fn rect_px(&self, r: &Rect) -> (i32, i32, i32, i32) {
        let (x0, y0) = self.px(r.min_x, r.max_z);
        let (x1, y1) = self.px(r.max_x, r.min_z);
        (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
    }

    /// 世界朝向（度）→ 屏幕上的单位方向向量 `(dx, dy)`。
    ///
    /// yaw 约定：**0° 朝 +X，90° 朝 +Z**（俯视逆时针为正），与
    /// `protocol::Transform::yaw` 同一套。所以 `dir = (cos, sin)`，
    /// 落到屏幕上 z 分量要取反（y 向下）。
    ///
    /// ⚠️ 如果 Unity 导出的 yaw 其实是「0° 朝 +Z」（Unity 原生 yaw 就是那样），
    ///    箭头会整体偏 90°。这种偏差**只改这一个函数**，别在别处再算一遍方向 ——
    ///    方向规则只有这一处正本。
    fn yaw_dir(yaw_deg: f64) -> (f64, f64) {
        let rad = yaw_deg.to_radians();
        (rad.cos(), -rad.sin())
    }

    /// 真实地图投影下的方向：X 翻转、Z 不翻（前端真实地图同一套）。
    fn yaw_dir_real(yaw_deg: f64) -> (f64, f64) {
        let rad = yaw_deg.to_radians();
        (-rad.cos(), rad.sin())
    }
}

// ---------------------------------------------------------------------------
// 渲染
// ---------------------------------------------------------------------------

/// 渲染成 PNG 字节。失败返回人话原因。
///
/// 绘制顺序是有讲究的（从下到上）：
/// 背景 → 可行走区 → 障碍 → 画板 → 边界框 → 网格 → 地标 → 座位 → 角色 → 玩家 → 刻度图例。
///
/// ⚠️ 障碍画在可行走区**之上**而不是从可行走区里做布尔减法：
///    「活动范围是一整块、障碍是盖在上面的灰块」这个语义对 `moveTo` 的
///    边界判定更好用（先判 bounds 再判 obstacles，两种越界能分别报）。
///    视觉上也正好是「挖空」的效果。
/// ⚠️ 网格画在障碍之后：不然灰色障碍块会把网格吞掉，那块区域就没法读数了。
pub fn render_png(input: &RenderInput<'_>) -> Result<Vec<u8>, String> {
    let bounds = &input.map.bounds;
    if !(bounds.max_x > bounds.min_x && bounds.max_z > bounds.min_z) {
        return Err(format!(
            "世界边界不合法，画不出图：X[{},{}] Z[{},{}]",
            bounds.min_x, bounds.max_x, bounds.min_z, bounds.max_z
        ));
    }

    let real_unity = input.map.island_polygon.len() >= 3;
    let (w, h) = canvas_size(bounds);
    let view = View::new_with(bounds, w, h, real_unity);
    let mut canvas = Canvas::new(w, h, COLOR_BACKGROUND);

    // ── 真实 Unity 场景清单（scene-map.json 带 islandPolygon）──────────────
    // 2026-12-19：照前端 2D 沙盘补全图层，不再只是「大矩形 + 障碍」。
    // 先画岛屿底色与可走多边形，再画它上面的各类细节。
    if real_unity {
        draw_island_and_walkable(&mut canvas, &view, input.map);
    } else {
        for r in &input.map.walkable {
            let (x0, y0, x1, y1) = view.rect_px(r);
            canvas.fill(x0, y0, x1, y1, COLOR_WALKABLE);
        }
        // 内置默认花园没有真实多边形，障碍矩形是它唯一的障碍表达，照旧画。
        // 真实地图（带 islandPolygon）的障碍由 zones 的斜多边形体现，
        // 不再盖这些轴对齐矩形 —— 否则鲸鱼池/影院/温室外面会多一圈方框，
        // 和前端 2D 沙盘画面对不上（前端只在可走判定里用 obstacles，不画它）。
        for r in &input.map.obstacles {
            let (x0, y0, x1, y1) = view.rect_px(r);
            canvas.fill(x0, y0, x1, y1, COLOR_OBSTACLE);
        }
    }
    if let Some(b) = &input.map.board {
        let (x0, y0, x1, y1) = view.rect_px(b);
        canvas.fill(x0, y0, x1, y1, COLOR_BOARD);
    }

    draw_grid(&mut canvas, &view, bounds);

    let (bx0, by0, bx1, by1) = view.content;
    canvas.fill(bx0, by0, bx1, by0, COLOR_BORDER);
    canvas.fill(bx0, by1, bx1, by1, COLOR_BORDER);
    canvas.fill(bx0, by0, bx0, by1, COLOR_BORDER);
    canvas.fill(bx1, by0, bx1, by1, COLOR_BORDER);

    if real_unity {
        draw_paths(&mut canvas, &view, input.map);
        draw_zones(&mut canvas, &view, input.map);
        draw_benches(&mut canvas, &view, input.map);
        draw_vegetation(&mut canvas, &view, input.map);
        draw_lights(&mut canvas, &view, input.map);
    }
    draw_landmarks(&mut canvas, &view, input.map);
    draw_seats(&mut canvas, &view, input.map);
    draw_spots(&mut canvas, &view, input.map);
    draw_characters(&mut canvas, &view, input);
    draw_player(&mut canvas, &view, input.snapshot);
    draw_axes(&mut canvas, &view, bounds);
    draw_legend(&mut canvas, w);

    canvas.to_png()
}

/// 真实地图底层：岛屿外形 + 可走面。
///
/// 可走面优先用 Unity NavMesh 三角网格（`nav_mesh`，正本，带真实的洞）；
/// 没有 nav_mesh 时才退回旧的 `walkable_polygon` 外包粗轮廓。
fn draw_island_and_walkable(canvas: &mut Canvas, view: &View, map: &SceneMap) {
    let island: Vec<(i32, i32)> = map
        .island_polygon
        .iter()
        .map(|p| view.px(p[0], p[1]))
        .collect();
    canvas.fill_polygon(&island, COLOR_ISLAND);
    canvas.stroke_polygon(&island, COLOR_BORDER);

    if let Some(nm) = &map.nav_mesh {
        // 逐三角形填充（偶奇填充对带洞三角网不适用，逐三角形最稳）。
        for t in &nm.triangles {
            if let (Some(a), Some(b), Some(c)) = (
                nm.vertices.get(t[0]),
                nm.vertices.get(t[1]),
                nm.vertices.get(t[2]),
            ) {
                let pa = view.px(a[0], a[1]);
                let pb = view.px(b[0], b[1]);
                let pc = view.px(c[0], c[1]);
                canvas.triangle(pa, pb, pc, COLOR_WALKABLE);
            }
        }
        return;
    }

    let walk: Vec<(i32, i32)> = map
        .walkable_polygon
        .iter()
        .map(|p| view.px(p[0], p[1]))
        .collect();
    if walk.len() >= 3 {
        canvas.fill_polygon(&walk, COLOR_WALKABLE);
        canvas.stroke_polygon(&walk, COLOR_ZONE_LINE);
    }
}

/// 石板小路圆点（`[x, z, r]`）。
fn draw_paths(canvas: &mut Canvas, view: &View, map: &SceneMap) {
    for p in &map.paths {
        let (cx, cy) = view.px(p[0], p[1]);
        let r = ((p[2] * view.scale * 0.46) as i32).max(2);
        canvas.disc(cx, cy, r, COLOR_PATH);
    }
}

/// 建筑/功能分区：只画轮廓线（不填充）。
///
/// ⚠️ 2026-12-19：不能像之前那样用不透明色块填充 —— 它是画在可走面之上的，
///    一填就把 Unity NavMesh 的绿色可走面盖掉一大块（凉亭/水池/影院/温室全变灰），
///    看起来像可走面被截没了。这里只描轮廓，可走面自己会透出来；
///    真正的「洞」由 NavMesh 三角网的空缺体现（没有三角形的地方就是走不了）。
fn draw_zones(canvas: &mut Canvas, view: &View, map: &SceneMap) {
    for z in &map.zones {
        if z.polygon.len() >= 3 {
            let pts: Vec<(i32, i32)> = z
                .polygon
                .iter()
                .map(|p| view.px(p[0], p[1]))
                .collect();
            canvas.stroke_polygon(&pts, COLOR_ZONE_LINE);
        } else {
            let (x0, y0, x1, y1) = view.rect_px(&z.rect);
            canvas.stroke_polygon(
                &[(x0, y0), (x1, y0), (x1, y1), (x0, y1)],
                COLOR_ZONE_LINE,
            );
        }
    }
}

/// 长椅精确多边形轮廓。
fn draw_benches(canvas: &mut Canvas, view: &View, map: &SceneMap) {
    for poly in &map.benches {
        if poly.len() < 3 {
            continue;
        }
        let pts: Vec<(i32, i32)> = poly.iter().map(|p| view.px(p[0], p[1])).collect();
        canvas.stroke_polygon(&pts, COLOR_BENCH);
    }
}

/// 树木/灌木/石头：圆点。
fn draw_vegetation(canvas: &mut Canvas, view: &View, map: &SceneMap) {
    for t in &map.trees {
        let (cx, cy) = view.px(t[0], t[1]);
        canvas.disc(cx, cy, ((t[2] * view.scale * 0.5) as i32).max(3), COLOR_VEGETATION);
    }
    for b in &map.bushes {
        let (cx, cy) = view.px(b[0], b[1]);
        canvas.disc(cx, cy, ((b[2] * view.scale * 0.5) as i32).max(2), COLOR_VEGETATION);
    }
    for r in &map.rocks {
        let (cx, cy) = view.px(r[0], r[1]);
        canvas.disc(cx, cy, ((r[2] * view.scale * 0.5) as i32).max(2), COLOR_OBSTACLE);
    }
}

/// 地灯光点。
fn draw_lights(canvas: &mut Canvas, view: &View, map: &SceneMap) {
    for l in &map.lights {
        let (cx, cy) = view.px(l[0], l[1]);
        canvas.disc(cx, cy, 2, COLOR_LIGHT);
    }
}

fn draw_grid(canvas: &mut Canvas, view: &View, bounds: &MapBounds) {
    let step = bounds.grid_step_m;
    if !step.is_finite() || step <= 0.0 {
        return;
    }
    // 防御：一份坏清单写出 step=0.000001 会画 2400 万条线，直接把渲染拖死。
    let cells_x = ((bounds.max_x - bounds.min_x) / step).abs();
    let cells_z = ((bounds.max_z - bounds.min_z) / step).abs();
    if cells_x > 400.0 || cells_z > 400.0 {
        tracing::warn!(
            "网格步长 {step} 相对世界边界过细（X {cells_x:.0} 格 / Z {cells_z:.0} 格），本次不画网格线"
        );
        return;
    }
    let (cx0, cy0, cx1, cy1) = view.content;

    let start = (bounds.min_x / step).ceil() as i64;
    let end = (bounds.max_x / step).floor() as i64;
    for k in start..=end {
        let (x, _) = view.px(k as f64 * step, 0.0);
        if x < cx0 || x > cx1 {
            continue;
        }
        // 每 5 格一条加粗的：读数时靠它数格子，不用去数细线。
        if k % 5 == 0 {
            canvas.fill(x - 1, cy0, x, cy1, COLOR_GRID_MAJOR);
        } else {
            canvas.fill(x, cy0, x, cy1, COLOR_GRID);
        }
    }
    let start = (bounds.min_z / step).ceil() as i64;
    let end = (bounds.max_z / step).floor() as i64;
    for k in start..=end {
        let (_, y) = view.px(0.0, k as f64 * step);
        if y < cy0 || y > cy1 {
            continue;
        }
        if k % 5 == 0 {
            canvas.fill(cx0, y - 1, cx1, y, COLOR_GRID_MAJOR);
        } else {
            canvas.fill(cx0, y, cx1, y, COLOR_GRID);
        }
    }
}

/// 地标：只画图形符号和 `L1`/`L2` 编号。
///
/// ⚠️ 中文名**不上图**。原因见文件头第 2 条：一张 5 个地标的图不值得拉一套
///    中文字形（体积大、还要处理缺字回退）。名字进 `summary`，
///    编号进图，两边靠 `L1` 对上。想看名字的宿主读文字就行。
fn draw_landmarks(canvas: &mut Canvas, view: &View, map: &SceneMap) {
    for (i, lm) in map.landmarks.iter().enumerate() {
        let (cx, cy) = view.px(lm.position.x, lm.position.z);
        match i % 3 {
            0 => canvas.ring(cx, cy, 7, 2, COLOR_LANDMARK),
            1 => {
                canvas.line(cx, cy - 7, cx - 7, cy + 6, COLOR_LANDMARK);
                canvas.line(cx, cy - 7, cx + 7, cy + 6, COLOR_LANDMARK);
                canvas.line(cx - 7, cy + 6, cx + 7, cy + 6, COLOR_LANDMARK);
            }
            _ => {
                canvas.line(cx, cy - 7, cx + 7, cy, COLOR_LANDMARK);
                canvas.line(cx + 7, cy, cx, cy + 7, COLOR_LANDMARK);
                canvas.line(cx, cy + 7, cx - 7, cy, COLOR_LANDMARK);
                canvas.line(cx - 7, cy, cx, cy - 7, COLOR_LANDMARK);
            }
        }
        let label = format!("L{}", i + 1);
        draw_text(canvas, cx + 10, cy - 3, &label, 1, COLOR_LANDMARK);
    }
}

/// 座位：普通座位画小圆，牌桌座位画方框 + `CARD` 标记。
///
/// ⚠️ 两者必须一眼分开：牌桌是三个人面对面、要轮流出牌的地方，
///    普通长椅是随便坐的。画成一个样，AI 会往牌桌上"坐下聊天"。
fn draw_seats(canvas: &mut Canvas, view: &View, map: &SceneMap) {
    for seat in &map.seats {
        let (cx, cy) = view.px(seat.position.x, seat.position.z);
        match seat.kind {
            SeatKind::Normal => {
                canvas.ring(cx, cy, 4, 2, COLOR_SEAT);
                let label = ascii_label(&seat.seat_id, 9);
                draw_text(canvas, cx + 7, cy - 3, &label, 1, COLOR_SEAT);
            }
            SeatKind::CardTable => {
                // 方形 = 牌桌座位；右下一道斜线像张牌的背面，比纯方框好认。
                canvas.fill(cx - 5, cy - 5, cx + 5, cy - 5, COLOR_SEAT);
                canvas.fill(cx - 5, cy + 5, cx + 5, cy + 5, COLOR_SEAT);
                canvas.fill(cx - 5, cy - 5, cx - 5, cy + 5, COLOR_SEAT);
                canvas.fill(cx + 5, cy - 5, cx + 5, cy + 5, COLOR_SEAT);
                canvas.line(cx - 2, cy + 2, cx + 2, cy - 2, COLOR_SEAT);
                let label = ascii_label(&seat.seat_id, 11);
                draw_text(canvas, cx + 8, cy - 12, &label, 1, COLOR_SEAT);
            }
        }
    }
}

/// 地标交互站位：蓝色小菱形 + 编号（只画站位 id 末尾两位，避免图面堆字）。
fn draw_spots(canvas: &mut Canvas, view: &View, map: &SceneMap) {
    for s in &map.spots {
        let (cx, cy) = view.px(s.position.x, s.position.z);
        canvas.fill(cx, cy - 4, cx, cy + 4, COLOR_SPOT);
        canvas.fill(cx - 4, cy, cx + 4, cy, COLOR_SPOT);
        let short: String = s
            .spot_id
            .rsplit('-')
            .next()
            .unwrap_or(&s.spot_id)
            .chars()
            .take(4)
            .collect();
        draw_text(canvas, cx + 6, cy - 3, &short, 1, COLOR_SPOT);
    }
}

/// 角色：在场实心绿圆 + 朝向箭头；不在场/呼叫中空心琥珀色圆。
fn draw_characters(canvas: &mut Canvas, view: &View, input: &RenderInput<'_>) {
    for ch in &input.snapshot.characters {
        let state = resolved_presence(input, ch);
        if state == PresenceState::Absent {
            // 完全不在场的人不画。理由：地图是"现在这里有谁"的图，
            // 把离场的人画上去会让 AI 以为他还在旁边，然后对着空气说话。
            // （呼叫中的要画 —— 那是"马上就到"，见下。）
            continue;
        }
        let (cx, cy) = view.px(ch.transform.position.x, ch.transform.position.z);
        match state {
            PresenceState::Present => {
                canvas.disc(cx, cy, 7, COLOR_PRESENT);
                // 箭头从圆心朝 yaw 方向伸出去，长度 20px 起（短了看不出方向）。
                let (dx, dy) = if view.real_unity {
                    View::yaw_dir_real(ch.transform.yaw)
                } else {
                    View::yaw_dir(ch.transform.yaw)
                };
                draw_arrow(canvas, cx, cy, dx, dy, 20, COLOR_PRESENT);
                let label = ascii_label(&ch.character_id, 10);
                let lw = text_width(&label, 1);
                draw_text(canvas, cx - lw / 2, cy - 20, &label, 1, COLOR_LABEL);
            }
            PresenceState::Calling => {
                // 空心圆 + 圆心一个小点：仍然"空心"，但和"在场"划得清。
                canvas.ring(cx, cy, 7, 2, COLOR_AWAY);
                canvas.disc(cx, cy, 2, COLOR_AWAY);
                let label = ascii_label(&ch.character_id, 10);
                let lw = text_width(&label, 1);
                draw_text(canvas, cx - lw / 2, cy - 20, &label, 1, COLOR_AWAY);
            }
            PresenceState::Absent => unreachable!("前面 continue 掉了"),
        }
    }
}

/// 玩家：蓝色三角 + 朝向箭头，和角色一眼分开。
fn draw_player(canvas: &mut Canvas, view: &View, snapshot: &SceneSnapshot) {
    let p = snapshot.player;
    let (cx, cy) = view.px(p.position.x, p.position.z);
    canvas.triangle(
        (cx, cy - 9),
        (cx + 8, cy + 7),
        (cx - 8, cy + 7),
        COLOR_PLAYER,
    );
    let (dx, dy) = if view.real_unity {
        View::yaw_dir_real(p.yaw)
    } else {
        View::yaw_dir(p.yaw)
    };
    draw_arrow(canvas, cx, cy, dx, dy, 22, COLOR_PLAYER);
    draw_text(canvas, cx - 9, cy + 11, "YOU", 1, COLOR_PLAYER);
}

/// 从 `(cx, cy)` 沿单位方向 `(dx, dy)` 画一条带箭头的线。
///
/// ⚠️ 箭头长度和头宽按像素定，不按世界距离缩放：刻度网格已经承担了"尺度"的
///    表达，箭头只需要表达**方向**。按世界距离缩放会让大花园里的小箭头
///    细到看不见（±100 米时 20 厘米的箭头只有 0.2 像素）。
fn draw_arrow(canvas: &mut Canvas, cx: i32, cy: i32, dx: f64, dy: f64, len: i32, c: Rgb) {
    let len = len as f64;
    let tip = (
        cx + (dx * len).round() as i32,
        cy + (dy * len).round() as i32,
    );
    canvas.line(cx, cy, tip.0, tip.1, c);
    // 箭头两翼：把方向反向转 ±150°，落在尾部附近。
    let head = 5.0;
    for angle in [150.0_f64.to_radians(), -150.0_f64.to_radians()] {
        let (s, co) = angle.sin_cos();
        let wx = dx * co - dy * s;
        let wy = dx * s + dy * co;
        canvas.line(
            tip.0,
            tip.1,
            tip.0 + (wx * head).round() as i32,
            tip.1 + (wy * head).round() as i32,
            c,
        );
    }
}

/// 刻度数字与轴名。
///
/// ⚠️ 刻度画的是**世界坐标原值**（如 `-12`、`-8`），不是格序号。
///    AI 要从图上直接读出去调 `moveTo` 的数是世界坐标；
///    画格序号等于让它再做一次乘法换算，那是它最容易算错的一步。
fn draw_axes(canvas: &mut Canvas, view: &View, bounds: &MapBounds) {
    let step = bounds.grid_step_m;
    if !step.is_finite() || step <= 0.0 {
        return;
    }
    let (cx0, cy0, cx1, cy1) = view.content;
    let label_y = (cy1 + 6).min(canvas.height as i32 - 9);

    let start = (bounds.min_x / step).ceil() as i64;
    let end = (bounds.max_x / step).floor() as i64;
    let mut k = start;
    while k <= end {
        let (x, _) = view.px(k as f64 * step, 0.0);
        if x >= cx0 && x <= cx1 {
            canvas.fill(x, cy1 + 1, x, cy1 + 4, COLOR_LABEL);
            let text = fmt_num(k as f64 * step);
            let tw = text_width(&text, 1);
            // 夹到画布内：最边上的刻度数字不能画到画布外面去（会被裁掉一半）。
            let tx = (x - tw / 2).clamp(0, canvas.width as i32 - tw);
            draw_text(canvas, tx, label_y, &text, 1, COLOR_LABEL);
        }
        k += 1;
    }

    let start = (bounds.min_z / step).ceil() as i64;
    let end = (bounds.max_z / step).floor() as i64;
    let mut k = start;
    while k <= end {
        let (_, y) = view.px(0.0, k as f64 * step);
        if y >= cy0 && y <= cy1 {
            canvas.fill(cx0 - 4, y, cx0 - 1, y, COLOR_LABEL);
            let text = fmt_num(k as f64 * step);
            let tw = text_width(&text, 1);
            let tx = (cx0 - 7 - tw).max(0);
            draw_text(canvas, tx, y - 3, &text, 1, COLOR_LABEL);
        }
        k += 1;
    }

    // 轴名：X 在右下，Z 在左上。只用来提醒"横是 X、竖是 Z（北在上）"。
    draw_text(canvas, cx1 - 6, cy1 + 14, "X", 1, COLOR_LABEL);
    draw_text(canvas, cx0 + 2, cy0 - 12, "Z", 1, COLOR_LABEL);
}

/// 顶部图例：每种颜色是什么。
///
/// ⚠️ 图例是给「第一次看这张图的宿主」看的。没有它，AI 只能靠猜绿块是
///    地板还是草，猜错就会说"我站在草地上"，而其实那是可行走区。
fn draw_legend(canvas: &mut Canvas, width: u32) {
    let items: &[(&str, Rgb)] = &[
        ("WALK", COLOR_WALKABLE),
        ("OBST", COLOR_OBSTACLE),
        ("BOARD", COLOR_BOARD),
        ("PRESENT", COLOR_PRESENT),
        ("CALLING", COLOR_AWAY),
        ("PLAYER", COLOR_PLAYER),
        ("SEAT", COLOR_SEAT),
        ("SPOT", COLOR_SPOT),
        ("LANDMARK", COLOR_LANDMARK),
    ];
    let mut x = MARGIN_PX as i32;
    let mut y = 8;
    for (label, color) in items {
        let need = 12 + 4 + text_width(label, 1) + 12;
        if x + need > width as i32 - 8 {
            x = MARGIN_PX as i32;
            y += 12;
        }
        canvas.fill(x, y, x + 9, y + 9, *color);
        draw_text(canvas, x + 13, y + 1, label, 1, COLOR_LABEL);
        x += need;
    }
}

// ---------------------------------------------------------------------------
// 文本兜底
// ---------------------------------------------------------------------------

/// 取角色当前态：优先看传入的三态表，表里没有才回落到 `present` 字段。
fn resolved_presence(input: &RenderInput<'_>, ch: &CharacterState) -> PresenceState {
    input
        .presence
        .get(&ch.character_id)
        .copied()
        // 表里没有 ⇒ 用现场快照自己的 `present`。这是 Unity 直接回报的事实，
        // 比"查不到"更有信息量，所以不默认成 Absent。
        .unwrap_or(if ch.present {
            PresenceState::Present
        } else {
            PresenceState::Absent
        })
}

/// 数字转文字，整数值不带小数点。
fn fmt_num(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.1}")
    }
}

/// 一行给人话总结。给不识图的宿主/纯文本场景兜底。
///
/// 例：「俯视网格图 1024x1024；世界 X[-12,12] Z[-12,12]（网格 2 米）；
///      玩家在 (3.0,-1.5) 朝 90°；在场 2 人：near、mid」
///
/// ⚠️ 里头的坐标是**世界坐标**，和图上刻度、`moveTo` 的入参同一套。
///    别在这个字符串里换单位或换坐标系（比如偏移到绘图原点），
///    那会让"看图"和"读文字"两条路给出两个答案。
pub fn summary_line(input: &RenderInput<'_>) -> String {
    let bounds = &input.map.bounds;
    let (w, h) = canvas_size(bounds);
    let player = input.snapshot.player;

    let mut present_names: Vec<String> = Vec::new();
    let mut calling_names: Vec<String> = Vec::new();
    for ch in &input.snapshot.characters {
        match resolved_presence(input, ch) {
            PresenceState::Present => present_names.push(ch.character_id.clone()),
            PresenceState::Calling => calling_names.push(ch.character_id.clone()),
            PresenceState::Absent => {}
        }
    }

    let mut s = format!(
        "俯视网格图 {w}x{h}；世界 X[{},{}] Z[{},{}]（网格 {} 米）；玩家在 ({:.1},{:.1}) 朝 {}°；在场 {} 人：{}",
        fmt_num(bounds.min_x),
        fmt_num(bounds.max_x),
        fmt_num(bounds.min_z),
        fmt_num(bounds.max_z),
        fmt_num(bounds.grid_step_m),
        player.position.x,
        player.position.z,
        fmt_num(player.yaw),
        present_names.len(),
        if present_names.is_empty() {
            "（无）".to_string()
        } else {
            present_names.join("、")
        },
    );
    if !calling_names.is_empty() {
        s.push_str(&format!(
            "；呼叫中 {} 人：{}",
            calling_names.len(),
            calling_names.join("、")
        ));
    }
    if input.map.source == MapSource::Builtin {
        // 说明它是内置占位，不是真场景。否则 AI 会把"地图上没有那个新椅子"
        // 当成事实，而其实只是清单还没导出。
        s.push_str("；注：用的是内置默认花园清单（scene-map.json 未提供）");
    }
    s
}

// ---------------------------------------------------------------------------
// base64 与回包组装
// ---------------------------------------------------------------------------

/// 标准 base64（RFC 4648，带 `=` 填充）。
///
/// ⚠️ 工程里没有现成的 base64 helper 可复用（`src/http/assets.rs`、
///    `src/store.rs` 里只存取 base64 字符串，不解码；`base64` crate 只在
///    主仓的 `rust/crates/console-mcp` 里，这个包没有这个依赖）。
///    所以这里手搓一份 30 行的实现，而不是为一个编码加一个依赖。
///    padding 写法由 `tests/map_render.rs::to_base64_matches_known_vector`
///    用 RFC 4648 的标准向量钉死（`Zg==` / `Zm8=` / `Zm9v` 等）。
pub fn to_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(n >> 18) as usize & 0x3f] as char);
        out.push(TABLE[(n >> 12) as usize & 0x3f] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(n >> 6) as usize & 0x3f] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[n as usize & 0x3f] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// 组装成 `ReadPayload::Map` 可直接用的 `(summary, bounds, BoardImage)`。
///
/// ⚠️ `mime_type` 写死 `image/png`：跨仓契约那边按 `mimeType` 拼 MCP `image` 块，
///    给错了宿主会渲染失败（`console-mcp/src/garden.rs` 会拿它挑解码路径）。
///    `png` crate 只会出 PNG，所以这里是常量，不是"猜"。
pub fn render_payload(input: &RenderInput<'_>) -> Result<(String, MapBounds, BoardImage), String> {
    let bytes = render_png(input)?;
    Ok((
        summary_line(input),
        input.map.bounds,
        BoardImage {
            data: to_base64(&bytes),
            mime_type: "image/png".to_string(),
        },
    ))
}

/// 一步到位给出 `ReadPayload::Map`。
///
/// 给 `http/tools.rs` 的 `ReadQuery::Map` 分支用：那边拿到 payload 直接回包，
/// 不必自己拼 `(summary, bounds, image)` 三个字段 —— 少一处能拼错的地方。
pub fn render_read_payload(
    input: &RenderInput<'_>,
) -> Result<crate::protocol::ReadPayload, String> {
    let (summary, bounds, image) = render_payload(input)?;
    Ok(crate::protocol::ReadPayload::Map {
        summary,
        bounds,
        image,
    })
}
