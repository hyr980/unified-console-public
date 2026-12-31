//! 动作重定向：SOMA77 BVH 源包 → 目标骨架 `rot-track` v1。
//!
//! 迁自旧 `pc-console/workers/bvh.py` + `worker.py::_retarget_reply`（同一份公式与校验），
//! 让 console-garden 自己出目标轨道，Unity 的 `RotTrackClip.cs` 直接能吃。
//!
//! 流程（与旧实现一一对应）：
//! 1. 解析 BVH 的 HIERARCHY（树、每个关节的 CHANNELS 顺序、OFFSET）与 MOTION（帧数/帧时长/数据）；
//! 2. 按每帧每关节自己的 CHANNELS 顺序拼出局部旋转（四元数 XYZW，源坐标）；
//! 3. 对 `jointMap` 里的每一对：`target_local = targetRest * (B * inv(sourceRest) * source_cur * inv(B))`；
//! 4. 输出 rot-track v1：一行 UTF-8 JSON 头（LF 结尾）+ 帧优先的 little-endian float32 XYZW。
//!
//! 重要约定（都是旧实现踩过的坑，照搬不是偷懒）：
//! - `sourceRest` 不能从动画第 0 帧取（Kimodo 导出器没插静止帧）。它来自 SOMA 标准 T-pose 基准。
//! - 角度按关节自己声明的 CHANNELS 顺序组合，不能固定 XYZ。
//! - 头里的 `dataOffset` 依赖自身长度，要循环到稳定。
//! - 头里 `jointOrder` 是 `HumanBodyBones` 名，Unity 的 `RotTrackClip.TryGetBone` 严格校验。

use std::collections::HashMap;
use std::path::Path;

mod contact;
pub use contact::HandContact;

// ── 规格文件加载 ──────────────────────────────────────────────────

/// 规格文件的磁盘形态：`{ "characters": { "fish": { ...规格... } } }`。
/// 与旧 pc-console `[retarget.characters.<id>]` 同义，只是换成 JSON 方便 Unity 侧一起读。
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpecFile {
    #[serde(default)]
    characters: HashMap<String, RawSpec>,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSpec {
    target_skeleton: String,
    target_skeleton_version: u32,
    mapping_version: u32,
    #[serde(default = "default_root_motion")]
    root_motion: String,
    /// `[[源关节, 目标骨骼], ...]`
    joint_map: Vec<(String, String)>,
    source_rest: Vec<[f64; 4]>,
    target_rest: Vec<[f64; 4]>,
    basis: Vec<[f64; 4]>,
}

fn default_root_motion() -> String {
    "in_place".to_string()
}

/// 全部角色的重定向规格。空表 = 没配置任何角色，此时动作要明确失败。
#[derive(Debug, Clone, Default)]
pub struct RetargetConfig {
    pub characters: HashMap<String, CharacterRetarget>,
}

impl RetargetConfig {
    pub fn is_empty(&self) -> bool {
        self.characters.is_empty()
    }

    pub fn for_character(&self, character_id: &str) -> Option<&CharacterRetarget> {
        self.characters.get(character_id)
    }

    /// 从 JSON 文本解析并校验（错误可读，不静默丢角色）。
    pub fn from_json(text: &str) -> Result<Self, RetargetError> {
        let f: SpecFile =
            serde_json::from_str(text).map_err(|e| RetargetError(format!("重定向规格 JSON 解析失败：{e}")))?;
        let mut characters = HashMap::new();
        for (who, raw) in f.characters {
            let spec = CharacterRetarget {
                target_skeleton: raw.target_skeleton,
                target_skeleton_version: raw.target_skeleton_version,
                mapping_version: raw.mapping_version,
                joint_map: raw.joint_map,
                source_rest: raw.source_rest,
                target_rest: raw.target_rest,
                basis: raw.basis,
                root_motion: raw.root_motion,
            };
            spec.validate()
                .map_err(|e| RetargetError(format!("角色 {who} 的重定向配置有误：{}", e.0)))?;
            characters.insert(who, spec);
        }
        Ok(Self { characters })
    }

    /// 读文件。文件不存在返回空表（不是错误：没配置就不重定向，动作明确失败）。
    pub fn load(path: &Path) -> Result<Self, RetargetError> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_json(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(RetargetError(format!("{} 读取失败：{e}", path.display()))),
        }
    }
}

// ── BVH 解析 ────────────────────────────────────────────────────────
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetargetError(pub String);

impl std::fmt::Display for RetargetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RetargetError {}

fn err<T>(msg: impl Into<String>) -> Result<T, RetargetError> {
    Err(RetargetError(msg.into()))
}

// ── BVH 解析 ────────────────────────────────────────────────────────

/// 一个关节：名字、父级下标（-1 = 根）、通道顺序、rest 偏移、自身下标（深度优先序）。
#[derive(Debug, Clone)]
pub struct Joint {
    pub name: String,
    pub parent: i32,
    pub channels: Vec<String>,
    pub offset: [f64; 3],
    pub index: usize,
}

/// 解析好的 BVH。
#[derive(Debug, Clone)]
pub struct Bvh {
    pub joints: Vec<Joint>,
    pub frames: Vec<Vec<f64>>,
    pub frame_time: f64,
}

impl Bvh {
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.joints.iter().find(|j| j.name == name).map(|j| j.index)
    }
}

struct Tokens {
    toks: Vec<String>,
    pos: usize,
}

impl Tokens {
    fn new(text: &str) -> Self {
        let mut toks = Vec::new();
        for line in text.lines() {
            let line = match line.find('#') {
                Some(i) => &line[..i],
                None => line,
            };
            toks.extend(line.split_whitespace().map(|s| s.to_string()));
        }
        Self { toks, pos: 0 }
    }

    fn next(&mut self, what: &str) -> Result<String, RetargetError> {
        if let Some(t) = self.toks.get(self.pos).cloned() {
            self.pos += 1;
            Ok(t)
        } else {
            err(format!("BVH 在读取 {what} 时提前结束"))
        }
    }

    fn expect(&mut self, want: &str, what: &str) -> Result<(), RetargetError> {
        let tok = self.next(what)?;
        if tok != want {
            return err(format!("{what} 处应为 {want:?}，实得 {tok:?}"));
        }
        Ok(())
    }
}

/// BVH 原始输入字节上限（32 MiB）。
pub const MAX_BVH_BYTES: usize = 32 * 1024 * 1024;
/// BVH 骨架最大关节数（Core27=27，SOMA77=77）。
pub const MAX_BVH_JOINTS: usize = 512;
/// BVH 骨架递归最大深度。
pub const MAX_BVH_DEPTH: usize = 64;
/// 单个关节允许的最大 CHANNELS 数量（常规为 3 或 6）。
pub const MAX_BVH_CHANNELS_PER_JOINT: usize = 64;
/// 全骨架所有关节 CHANNELS 总数上限。
pub const MAX_BVH_TOTAL_CHANNELS: usize = 4096;
/// BVH 允许的最大帧数。
pub const MAX_BVH_FRAMES: usize = 100_000;
/// BVH MOTION 段总标量值上限（frames × total_channels）。
pub const MAX_BVH_TOTAL_VALUES: usize = 4_000_000;

/// 解析 BVH 字节。错误一律 `RetargetError`。
pub fn parse_bvh(data: &[u8]) -> Result<Bvh, RetargetError> {
    if data.len() > MAX_BVH_BYTES {
        return err(format!(
            "BVH 体积 {} 字节超过上限 {MAX_BVH_BYTES} 字节",
            data.len()
        ));
    }
    let text = std::str::from_utf8(data)
        .map_err(|e| RetargetError(format!("BVH 不是 UTF-8 文本：{e}")))?;
    let mut t = Tokens::new(text);
    t.expect("HIERARCHY", "文件开头")?;

    let mut joints: Vec<Joint> = Vec::new();
    let mut total_channels: usize = 0;

    // ROOT 与 JOINT 结构完全相同，用同一个递归。
    fn read_joint(
        t: &mut Tokens,
        joints: &mut Vec<Joint>,
        total_channels: &mut usize,
        depth: usize,
        kind: &str,
        name: String,
        parent_index: i32,
    ) -> Result<usize, RetargetError> {
        if depth > MAX_BVH_DEPTH {
            return err(format!(
                "BVH 骨架嵌套深度超过上限 {MAX_BVH_DEPTH}（在 {kind} {name}）"
            ));
        }
        if joints.len() >= MAX_BVH_JOINTS {
            return err(format!(
                "BVH 关节数超过上限 {MAX_BVH_JOINTS}（在 {kind} {name}）"
            ));
        }
        t.expect("{", &format!("{kind} {name} 的定义"))?;
        let me = joints.len();
        joints.push(Joint {
            name: name.clone(),
            parent: parent_index,
            channels: Vec::new(),
            offset: [0.0, 0.0, 0.0],
            index: me,
        });
        loop {
            let tok = t.next(&format!("{kind} {name} 的内容"))?;
            match tok.as_str() {
                "OFFSET" => {
                    let x = parse_f64(&t.next("OFFSET x")?, "OFFSET x")?;
                    let y = parse_f64(&t.next("OFFSET y")?, "OFFSET y")?;
                    let z = parse_f64(&t.next("OFFSET z")?, "OFFSET z")?;
                    joints[me].offset = [x, y, z];
                }
                "CHANNELS" => {
                    let raw = t.next("CHANNELS 数量")?;
                    let n: usize = raw
                        .parse()
                        .map_err(|_| RetargetError(format!("CHANNELS 数量不是整数：{raw:?}")))?;
                    if n > MAX_BVH_CHANNELS_PER_JOINT {
                        return err(format!(
                            "{kind} {name} 的 CHANNELS 数量 {n} 超过单关节上限 {MAX_BVH_CHANNELS_PER_JOINT}"
                        ));
                    }
                    let next_total = total_channels.checked_add(n).ok_or_else(|| {
                        RetargetError("BVH CHANNELS 总数溢出".to_string())
                    })?;
                    if next_total > MAX_BVH_TOTAL_CHANNELS {
                        return err(format!(
                            "BVH CHANNELS 总数 {next_total} 超过上限 {MAX_BVH_TOTAL_CHANNELS}"
                        ));
                    }
                    let remaining = t.toks.len().saturating_sub(t.pos);
                    if n > remaining {
                        return err(format!(
                            "{kind} {name} 声明 {n} 个 CHANNELS，但剩余 token 只有 {remaining}"
                        ));
                    }
                    *total_channels = next_total;
                    let mut ch = Vec::with_capacity(n);
                    for _ in 0..n {
                        ch.push(t.next("CHANNELS 名")?);
                    }
                    joints[me].channels = ch;
                }
                "JOINT" => {
                    let child_name = t.next("JOINT 名")?;
                    read_joint(
                        t,
                        joints,
                        total_channels,
                        depth + 1,
                        "JOINT",
                        child_name,
                        me as i32,
                    )?;
                }
                "End" => {
                    // `End Site { ... }` 两个词；也接受只写 `End {` 的变体。
                    let mut nxt = t.next("End Site 定义")?;
                    if nxt == "Site" {
                        nxt = t.next("End Site 的左花括号")?;
                    }
                    if nxt != "{" {
                        return err(format!(
                            "{kind} {name} 里的 End Site 格式不对（期望 `{{`，实得 {nxt:?}）"
                        ));
                    }
                    let mut depth = 1;
                    while depth > 0 {
                        let tok2 = t.next("End Site 内容")?;
                        if tok2 == "{" {
                            depth += 1;
                        } else if tok2 == "}" {
                            depth -= 1;
                        }
                    }
                }
                "}" => break,
                other => {
                    return err(format!("{kind} {name} 里出现不认识的 token：{other:?}"));
                }
            }
        }
        Ok(me)
    }

    t.expect("ROOT", "HIERARCHY 下")?;
    let root_name = t.next("ROOT 名")?;
    read_joint(
        &mut t,
        &mut joints,
        &mut total_channels,
        0,
        "ROOT",
        root_name,
        -1,
    )?;

    // MOTION 段
    loop {
        let tok = t.next("MOTION 段")?;
        if tok == "MOTION" {
            break;
        }
    }
    t.expect("Frames:", "MOTION 后")?;
    let raw = t.next("帧数")?;
    let declared: usize = raw
        .parse()
        .map_err(|_| RetargetError(format!("Frames 不是整数：{raw:?}")))?;
    if declared == 0 {
        return err("Frames 必须为正整数，实得 0");
    }
    if declared > MAX_BVH_FRAMES {
        return err(format!("Frames 数量 {declared} 超过上限 {MAX_BVH_FRAMES}"));
    }
    t.expect("Frame", "Frames: 后")?;
    t.expect("Time:", "Frame 后")?;
    let frame_time = parse_f64(&t.next("帧时长")?, "Frame Time")?;
    if !(frame_time.is_finite() && frame_time > 0.0) {
        return err(format!("Frame Time 必须是正的有限数，实得 {frame_time}"));
    }

    let width: usize = total_channels;
    let total_values = declared
        .checked_mul(width)
        .ok_or_else(|| RetargetError("BVH 帧数据尺寸溢出".to_string()))?;
    if total_values > MAX_BVH_TOTAL_VALUES {
        return err(format!(
            "BVH 帧数据总量 {total_values} 超过上限 {MAX_BVH_TOTAL_VALUES}"
        ));
    }
    let remaining = t.toks.len().saturating_sub(t.pos);
    if total_values > remaining {
        return err(format!(
            "BVH 声明 {declared} 帧 × {width} 通道 = {total_values} 个数值，但剩余 token 只有 {remaining}"
        ));
    }
    let mut frames = Vec::with_capacity(declared.min(4096));
    for _ in 0..declared {
        let mut row = Vec::with_capacity(width);
        for _ in 0..width {
            let raw = t.next("帧数据")?;
            let v = parse_f64(&raw, "帧数据")?;
            row.push(v);
        }
        frames.push(row);
    }

    Ok(Bvh {
        joints,
        frames,
        frame_time,
    })
}

fn parse_f64(raw: &str, what: &str) -> Result<f64, RetargetError> {
    let v: f64 = raw
        .parse()
        .map_err(|_| RetargetError(format!("{what} 不是数字：{raw:?}")))?;
    if !v.is_finite() {
        return err(format!("{what} 里有非有限数：{raw:?}"));
    }
    Ok(v)
}

// ── 四元数（XYZW） ────────────────────────────────────────────────

pub type Quat = [f64; 4];

pub const IDENTITY: Quat = [0.0, 0.0, 0.0, 1.0];

fn quat_mul(a: Quat, b: Quat) -> Quat {
    let (ax, ay, az, aw) = (a[0], a[1], a[2], a[3]);
    let (bx, by, bz, bw) = (b[0], b[1], b[2], b[3]);
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

fn quat_normalize(q: Quat) -> Quat {
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if n == 0.0 || !n.is_finite() {
        return IDENTITY;
    }
    [q[0] / n, q[1] / n, q[2] / n, q[3] / n]
}

fn quat_conjugate(q: Quat) -> Quat {
    [-q[0], -q[1], -q[2], q[3]]
}

fn axis_quat(axis: &str, degrees: f64) -> Quat {
    let h = degrees.to_radians() * 0.5;
    let (s, c) = (h.sin(), h.cos());
    match axis {
        "X" => [s, 0.0, 0.0, c],
        "Y" => [0.0, s, 0.0, c],
        "Z" => [0.0, 0.0, s, c],
        _ => IDENTITY,
    }
}

/// 某关节在自己声明的 CHANNELS 顺序下的局部旋转。
///
/// BVH 规范为内旋（intrinsic）：先列的是外层旋转，后列的是内层旋转。
/// 对列向量约定，组合顺序是 q = q_先 × q_中 × q_后（例如 `Zrotation Xrotation Yrotation`
/// 对应 `Rz @ Rx @ Ry`，与 `ardy_engine.py` 导出一致），因此按声明正序右乘。
pub fn joint_rotation_from_channels(joint: &Joint, row: &[f64], column_offset: usize) -> Quat {
    let mut q = IDENTITY;
    for i in 0..joint.channels.len() {
        let ch = &joint.channels[i];
        if ch != "Xrotation" && ch != "Yrotation" && ch != "Zrotation" {
            continue; // X/Y/Zposition 不参与旋转
        }
        let axis = &ch[0..1];
        let v = row.get(column_offset + i).copied().unwrap_or(0.0);
        q = quat_mul(q, axis_quat(axis, v));
    }
    quat_normalize(q)
}

/// 某帧里全部关节的局部旋转（按 joints 顺序）。
pub fn frame_rotations(bvh: &Bvh, frame_index: usize) -> Vec<Quat> {
    let row = &bvh.frames[frame_index];
    let mut out = Vec::with_capacity(bvh.joints.len());
    let mut col = 0usize;
    for j in &bvh.joints {
        out.push(joint_rotation_from_channels(j, row, col));
        col += j.channels.len();
    }
    out
}

/// 把源关节姿势搬到目标骨骼：
/// `delta_s = inv(source_rest) * source_current; delta_t = B * delta_s * inv(B); target = target_rest * delta_t`
pub fn retarget_rotation(source_rest: Quat, source_current: Quat, target_rest: Quat, basis: Quat) -> Quat {
    let inv_rest = quat_conjugate(quat_normalize(source_rest));
    let delta_s = quat_mul(inv_rest, quat_normalize(source_current));
    let delta_t = quat_mul(quat_mul(quat_normalize(basis), delta_s), quat_conjugate(quat_normalize(basis)));
    quat_normalize(quat_mul(quat_normalize(target_rest), delta_t))
}

/// Core27 has two spine joints with no VRM slot on some characters. Fold only
/// the known chain and only when no other output already uses the omitted joint.
fn core27_spine_folds(src: &Bvh, spec: &CharacterRetarget) -> Vec<(usize, usize, bool)> {
    let [Some(hips), Some(lower), Some(middle), Some(upper), Some(top)] =
        ["Hips", "Spine", "Spine1", "Spine2", "Spine3"].map(|name| src.index_of(name))
    else {
        return Vec::new();
    };
    if src.joints[hips].parent != -1
        || src.joints[lower].parent != hips as i32
        || src.joints[middle].parent != lower as i32
        || src.joints[upper].parent != middle as i32
        || src.joints[top].parent != upper as i32
    {
        return Vec::new();
    }

    let mut folds = Vec::new();
    for (from, to, missing, before) in [
        ("Spine1", "Spine", lower, true),
        ("Spine2", "Chest", top, false),
    ] {
        if spec.joint_map.iter().any(|(s, _)| s == &src.joints[missing].name) {
            continue;
        }
        if let Some(slot) = spec.joint_map.iter().position(|(s, t)| s == from && t == to) {
            folds.push((slot, missing, before));
        }
    }
    folds
}

// ── 重定向规格与产物 ──────────────────────────────────────────────

/// 一个角色的重定向规格（与旧 pc-console `[retarget.characters.<id>]` 同义）。
#[derive(Debug, Clone)]
pub struct CharacterRetarget {
    pub target_skeleton: String,
    pub target_skeleton_version: u32,
    pub mapping_version: u32,
    /// 源关节名 → 目标 HumanBodyBones 名，按顺序。
    pub joint_map: Vec<(String, String)>,
    /// 源骨架各关节 rest 局部旋转，按 joint_map 的 from 顺序。
    pub source_rest: Vec<Quat>,
    /// 目标骨骼在 Unity 导入后的 rest 局部旋转，按 joint_map 的 to 顺序。
    pub target_rest: Vec<Quat>,
    /// 每根骨骼的局部轴基变换 B（XYZW 单位四元数），按 joint_map 顺序。
    pub basis: Vec<Quat>,
    /// `in_place` / `local_offset` / `world_position`。首版只接 in_place。
    pub root_motion: String,
}

impl CharacterRetarget {
    pub fn validate(&self) -> Result<(), RetargetError> {
        let n = self.joint_map.len();
        if n == 0 {
            return err("jointMap 为空");
        }
        if self.source_rest.len() != n {
            return err(format!(
                "sourceRest 有 {} 项，jointMap 有 {n} 项，必须一一对应",
                self.source_rest.len()
            ));
        }
        if self.target_rest.len() != n {
            return err(format!(
                "targetRest 有 {} 项，jointMap 有 {n} 项，必须一一对应",
                self.target_rest.len()
            ));
        }
        if self.basis.len() != n {
            return err(format!(
                "basis 有 {} 项，jointMap 有 {n} 项，必须一一对应",
                self.basis.len()
            ));
        }
        for (i, q) in self.basis.iter().enumerate() {
            let n2 = q.iter().map(|v| v * v).sum::<f64>();
            if q.iter().any(|v| !v.is_finite()) || n2 < 1e-12 {
                return err(format!("basis[{i}] 非有限或零范数（不是有效旋转）"));
            }
        }
        for (i, q) in self.source_rest.iter().enumerate() {
            let n2 = q.iter().map(|v| v * v).sum::<f64>();
            if q.iter().any(|v| !v.is_finite()) || n2 < 1e-12 {
                return err(format!("sourceRest[{i}] 非有限或零范数"));
            }
        }
        for (i, q) in self.target_rest.iter().enumerate() {
            let n2 = q.iter().map(|v| v * v).sum::<f64>();
            if q.iter().any(|v| !v.is_finite()) || n2 < 1e-12 {
                return err(format!("targetRest[{i}] 非有限或零范数"));
            }
        }
        if self.root_motion != "in_place" {
            return err(format!(
                "首版只支持 in_place 根运动，收到 {:?}",
                self.root_motion
            ));
        }
        Ok(())
    }
}

/// 重定向结果：rot-track v1 原始字节（头 + 二进制）。
#[derive(Debug, Clone)]
pub struct RotTrack {
    pub bytes: Vec<u8>,
    pub frame_count: usize,
    pub joint_count: usize,
    pub fps: f64,
    pub duration_ms: u32,
    pub data_offset: usize,
}

/// 把 BVH 源包重定向成目标骨架的 rot-track v1。
///
/// 与旧 worker.py::_retarget_reply 的校验、公式、头字段一一对应。
pub fn retarget_bvh_to_rot_track(bvh_bytes: &[u8], spec: &CharacterRetarget) -> Result<RotTrack, RetargetError> {
    retarget_with_contact(bvh_bytes, spec, None)
}

pub fn retarget_with_contact(
    bvh_bytes: &[u8],
    spec: &CharacterRetarget,
    contact: Option<HandContact>,
) -> Result<RotTrack, RetargetError> {
    spec.validate()?;

    if bvh_bytes.is_empty() {
        return err("源包载荷为空");
    }
    let src = parse_bvh(bvh_bytes)?;

    let mut missing: Vec<&str> = Vec::new();
    for (from, _) in &spec.joint_map {
        if src.index_of(from).is_none() {
            missing.push(from);
        }
    }
    if !missing.is_empty() {
        return err(format!(
            "源骨架里找不到这些关节：{}",
            missing.iter().take(8).cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    let src_indices: Vec<usize> = spec
        .joint_map
        .iter()
        .map(|(from, _)| src.index_of(from).unwrap())
        .collect();
    let joint_order: Vec<&str> = spec.joint_map.iter().map(|(_, to)| to.as_str()).collect();
    let folds = core27_spine_folds(&src, spec);

    // 逐帧算目标骨骼局部旋转；先收集再写，避免头长度反复变化时重算。
    let mut per_frame: Vec<Vec<Quat>> = Vec::with_capacity(src.frame_count());
    let mut contact_samples = contact.and_then(|mode| contact::Sampler::new(mode, &src, &spec.joint_map));
    for fi in 0..src.frame_count() {
        let rots = frame_rotations(&src, fi);
        if let Some(sampler) = &mut contact_samples {
            sampler.push_frame(&src, &rots);
        }
        let mut row = Vec::with_capacity(src_indices.len());
        for (k, &idx) in src_indices.iter().enumerate() {
            let q = retarget_rotation(
                spec.source_rest[k],
                rots[idx],
                spec.target_rest[k],
                spec.basis[k],
            );
            row.push(q);
        }
        for &(slot, extra, before) in &folds {
            let mapped = rots[src_indices[slot]];
            let combined = if before {
                quat_mul(rots[extra], mapped)
            } else {
                quat_mul(mapped, rots[extra])
            };
            row[slot] = retarget_rotation(
                spec.source_rest[slot],
                combined,
                spec.target_rest[slot],
                spec.basis[slot],
            );
        }
        per_frame.push(row);
    }

    // rot-track v1 头。字段名/顺序与旧实现一致；serde_json 的 Map 默认按键名字典序
    // 排序（除非开 preserve_order feature），所以这里手工按固定顺序输出，避免
    // 依赖 feature 开关。dataOffset 依赖自身长度 → 循环到稳定。
    let fps = 1.0 / src.frame_time;
    let duration_ms = (src.frame_count() as f64 * src.frame_time * 1000.0).round() as u32;
    let mut data_offset = 0usize;
    let mut head_line: Vec<u8>;
    let mut tries = 0;
    let hand_contact = contact_samples.and_then(contact::Sampler::finish);
    loop {
        tries += 1;
        if tries > 8 {
            return err("dataOffset 在 8 轮内未稳定（头字段异常）");
        }
        let mut map = serde_json::Map::new();
        map.insert("format".into(), "rot-track".into());
        map.insert("formatVersion".into(), 1.into());
        map.insert("targetSkeleton".into(), spec.target_skeleton.clone().into());
        map.insert("targetSkeletonVersion".into(), spec.target_skeleton_version.into());
        map.insert("mappingVersion".into(), spec.mapping_version.into());
        map.insert("rootMotion".into(), spec.root_motion.clone().into());
        map.insert("jointOrder".into(), serde_json::json!(joint_order));
        map.insert("jointOrderSemantics".into(), "HumanBodyBones".into());
        map.insert("frameCount".into(), src.frame_count().into());
        map.insert("frameTimeSec".into(), serde_json::json!(src.frame_time));
        map.insert("fps".into(), serde_json::json!((fps * 1_000_000.0).round() / 1_000_000.0));
        map.insert("durationMs".into(), duration_ms.into());
        map.insert("dataOffset".into(), data_offset.into());
        map.insert("bytesPerJoint".into(), 16.into());
        if let Some(contact) = &hand_contact {
            map.insert("handContact".into(), contact.clone());
        }
        let s = serde_json::to_string(&serde_json::Value::Object(map))
            .map_err(|e| RetargetError(format!("rot-track 头序列化失败：{e}")))?;
        head_line = s.into_bytes();
        head_line.push(b'\n');
        if head_line.len() == data_offset {
            break;
        }
        data_offset = head_line.len();
    }

    let total_floats = per_frame.len() * spec.joint_map.len() * 4;
    let mut bytes = Vec::with_capacity(head_line.len() + total_floats * 4);
    bytes.extend_from_slice(&head_line);
    for row in &per_frame {
        for q in row {
            for v in q {
                bytes.extend_from_slice(&(*v as f32).to_le_bytes());
            }
        }
    }

    Ok(RotTrack {
        bytes,
        frame_count: src.frame_count(),
        joint_count: spec.joint_map.len(),
        fps: (fps * 1_000_000.0).round() / 1_000_000.0,
        duration_ms,
        data_offset,
    })
}

/// 从 BVH 文本里读取元信息（用于诊断/测试：真实源包帧数与帧时长）。
#[derive(Debug, Clone, PartialEq)]
pub struct BvhMeta {
    pub frames: usize,
    pub frame_time: f64,
    pub joint_count: usize,
    pub width: usize,
}

pub fn read_bvh_meta(data: &[u8]) -> Result<BvhMeta, RetargetError> {
    let b = parse_bvh(data)?;
    let width: usize = b.joints.iter().map(|j| j.channels.len()).sum();
    Ok(BvhMeta {
        frames: b.frame_count(),
        frame_time: b.frame_time,
        joint_count: b.joints.len(),
        width,
    })
}

/// 只做命名辅助：按名字查 joint 的 rest 偏移（诊断/映射表生成用）。
pub fn joint_offsets_by_name(bvh: &Bvh) -> HashMap<String, [f64; 3]> {
    bvh.joints.iter().map(|j| (j.name.clone(), j.offset)).collect()
}

/// 把重定向规格转成旧 pc-console 同义的 JSON 文本（诊断/测试用）。
pub fn config_to_json(cfg: &RetargetConfig) -> String {
    let mut chars = serde_json::Map::new();
    for (id, s) in &cfg.characters {
        let mut m = serde_json::Map::new();
        m.insert("targetSkeleton".into(), s.target_skeleton.clone().into());
        m.insert("targetSkeletonVersion".into(), s.target_skeleton_version.into());
        m.insert("mappingVersion".into(), s.mapping_version.into());
        m.insert("rootMotion".into(), s.root_motion.clone().into());
        m.insert(
            "jointMap".into(),
            serde_json::json!(s.joint_map.iter().map(|(a, b)| [a.clone(), b.clone()]).collect::<Vec<_>>()),
        );
        m.insert("sourceRest".into(), serde_json::json!(s.source_rest));
        m.insert("targetRest".into(), serde_json::json!(s.target_rest));
        m.insert("basis".into(), serde_json::json!(s.basis));
        chars.insert(id.clone(), serde_json::Value::Object(m));
    }
    serde_json::json!({ "characters": chars }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 极简 BVH：一个根两个子，通道 ZYX（与 SOMA 一致）。
    const MINI_BVH: &str = "\
HIERARCHY
ROOT Root
{
  OFFSET 0.0 0.0 0.0
  CHANNELS 6 Xposition Yposition Zposition Zrotation Yrotation Xrotation
  JOINT Hips
  {
    OFFSET 0.0 100.0 0.0
    CHANNELS 3 Zrotation Yrotation Xrotation
    JOINT Spine1
    {
      OFFSET -0.01 5.0 -0.05
      CHANNELS 3 Zrotation Yrotation Xrotation
      End Site
      {
        OFFSET 0.0 10.0 0.0
      }
    }
    JOINT LeftArm
    {
      OFFSET 15.0 0.0 0.0
      CHANNELS 3 Zrotation Yrotation Xrotation
      End Site
      {
        OFFSET 20.0 0.0 0.0
      }
    }
  }
}
MOTION
Frames: 3
Frame Time: 0.03333333333333333
0 0 0 0 0 0   0 0 0   0 0 0   0 0 0
0 0 0 0 0 0   0 0 0   0 0 0   30 0 0
0 0 0 0 0 0   0 45 0   0 0 0   0 10 0
";

    fn identity_spec(pairs: &[(&str, &str)]) -> CharacterRetarget {
        let n = pairs.len();
        CharacterRetarget {
            target_skeleton: "test".into(),
            target_skeleton_version: 1,
            mapping_version: 1,
            joint_map: pairs
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
            source_rest: vec![IDENTITY; n],
            target_rest: vec![IDENTITY; n],
            basis: vec![IDENTITY; n],
            root_motion: "in_place".into(),
        }
    }

    #[test]
    fn parses_hierarchy_and_motion() {
        let b = parse_bvh(MINI_BVH.as_bytes()).unwrap();
        assert_eq!(b.joints.len(), 4);
        assert_eq!(b.joints[0].name, "Root");
        assert_eq!(b.joints[0].parent, -1);
        assert_eq!(b.joints[1].name, "Hips");
        assert_eq!(b.joints[1].parent, 0);
        assert_eq!(b.joints[2].name, "Spine1");
        assert_eq!(b.joints[2].parent, 1);
        assert_eq!(b.joints[3].name, "LeftArm");
        assert_eq!(b.joints[3].parent, 1);
        assert_eq!(b.frame_count(), 3);
        assert!((b.frame_time - 0.03333333333333333).abs() < 1e-12);
        // 列布局：Root(6) | Hips(3) | Spine1(3) | LeftArm(3)；第 1 帧 LeftArm 的 Zrotation=30 在偏移 12
        assert_eq!(b.frames[1][12], 30.0);
    }

    #[test]
    fn channel_order_zyx_not_fixed_xyz() {
        // 第 2 帧 Hips = (Zrotation=0, Yrotation=45, Xrotation=0)，即绕 Y 45°
        let b = parse_bvh(MINI_BVH.as_bytes()).unwrap();
        let rots = frame_rotations(&b, 2);
        // Hips 是 joints[1]
        let q = rots[1];
        let expect = axis_quat("Y", 45.0);
        for i in 0..4 {
            assert!((q[i] - expect[i]).abs() < 1e-12, "q[{i}] {} vs {}", q[i], expect[i]);
        }
        // 第 1 帧 LeftArm Zrotation=30
        let rots1 = frame_rotations(&b, 1);
        let qa = rots1[3];
        let exp = axis_quat("Z", 30.0);
        for i in 0..4 {
            assert!((qa[i] - exp[i]).abs() < 1e-12);
        }
    }

    #[test]
    fn channel_order_multi_axis_is_intrinsic_forward_mul() {
        // Zrotation Xrotation Yrotation 必须按 Rz * Rx * Ry（正序右乘）组合，
        // 不能倒序成 Ry * Rx * Rz（否则肩/上臂等大角度多轴关节会歪 37~60°）。
        let j = Joint {
            name: "RightArm".into(),
            parent: 0,
            channels: vec!["Zrotation".into(), "Xrotation".into(), "Yrotation".into()],
            offset: [0.0; 3],
            index: 0,
        };
        let row = [53.3, 19.3, 64.1];
        let got = joint_rotation_from_channels(&j, &row, 0);
        let expected = quat_normalize(quat_mul(
            quat_mul(axis_quat("Z", 53.3), axis_quat("X", 19.3)),
            axis_quat("Y", 64.1),
        ));
        let dot: f64 = (0..4).map(|i| got[i] * expected[i]).sum::<f64>().abs();
        assert!(dot > 0.999999999, "got={got:?} expected={expected:?} dot={dot}");
    }

    #[test]
    fn retarget_identity_rest_copies_source_rotation() {
        let spec = identity_spec(&[("Hips", "Hips"), ("LeftArm", "LeftUpperArm")]);
        let out = retarget_bvh_to_rot_track(MINI_BVH.as_bytes(), &spec).unwrap();
        assert_eq!(out.frame_count, 3);
        assert_eq!(out.joint_count, 2);
        assert_eq!(out.data_offset, out.bytes.iter().position(|&b| b == b'\n').unwrap() + 1);
        // 头里 jointOrder 是目标名
        let head = std::str::from_utf8(&out.bytes[..out.data_offset - 1]).unwrap();
        assert!(head.contains("\"jointOrder\":[\"Hips\",\"LeftUpperArm\"]"));
        assert!(head.contains("\"jointOrderSemantics\":\"HumanBodyBones\""));
        assert!(head.contains("\"format\":\"rot-track\""));
        assert!(head.contains("\"formatVersion\":1"));
        assert!(head.contains("\"bytesPerJoint\":16"));
        assert!(head.contains("\"rootMotion\":\"in_place\""));
        // 数据区长度 = frames * joints * 16
        assert_eq!(out.bytes.len() - out.data_offset, 3 * 2 * 16);
        // 第 1 帧 LeftUpperArm 应是绕 Z 30°
        let off = out.data_offset + (1 * 2 + 1) * 16;
        let vals: Vec<f32> = (0..4)
            .map(|i| f32::from_le_bytes(out.bytes[off + i * 4..off + i * 4 + 4].try_into().unwrap()))
            .collect();
        let exp = axis_quat("Z", 30.0);
        for i in 0..4 {
            assert!((vals[i] as f64 - exp[i]).abs() < 1e-6, "{vals:?} vs {exp:?}");
        }
    }

    #[test]
    fn core27_folds_spine_in_chain_order_and_keeps_an_explicit_upper_chest() {
        let bvh = br"HIERARCHY
ROOT Hips { OFFSET 0 0 0 CHANNELS 3 Zrotation Xrotation Yrotation
  JOINT Spine { OFFSET 0 1 0 CHANNELS 3 Zrotation Xrotation Yrotation
    JOINT Spine1 { OFFSET 0 1 0 CHANNELS 3 Zrotation Xrotation Yrotation
      JOINT Spine2 { OFFSET 0 1 0 CHANNELS 3 Zrotation Xrotation Yrotation
        JOINT Spine3 { OFFSET 0 1 0 CHANNELS 3 Zrotation Xrotation Yrotation
          End Site { OFFSET 0 1 0 }
        }
      }
    }
  }
}
MOTION
Frames: 1
Frame Time: 0.05
0 0 0  40 0 0  0 30 0  10 0 0  0 0 20
";
        let mut pairs = vec![("Hips", "Hips"), ("Spine1", "Spine"), ("Spine2", "Chest")];
        for with_upper_chest in [false, true] {
            if with_upper_chest {
                pairs.push(("Spine3", "UpperChest"));
            }
            let track = retarget_bvh_to_rot_track(bvh, &identity_spec(&pairs)).unwrap();
            let got: Vec<Quat> = track.bytes[track.data_offset..]
                .chunks_exact(16)
                .map(|bytes| {
                    std::array::from_fn(|i| {
                        f32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap()) as f64
                    })
                })
                .collect();
            let lower = quat_mul(axis_quat("Z", 40.0), axis_quat("X", 30.0));
            let chest = axis_quat("Z", 10.0);
            let upper = axis_quat("Y", 20.0);
            let expected = if with_upper_chest {
                vec![IDENTITY, lower, chest, upper]
            } else {
                vec![IDENTITY, lower, quat_mul(chest, upper)]
            };
            for (got, expected) in got.iter().zip(expected) {
                assert!(got.iter().zip(expected).all(|(a, b)| (a - b).abs() < 1e-6));
            }
        }
    }

    #[test]
    fn retarget_applies_target_rest_and_basis() {
        // source_rest = 绕X 10°, current = 绕X 40° → delta_s = 绕X 30°
        // basis = X→Y 的轴变换：绕 X 的旋转在 Y 系里是绕 Y 30°
        // target_rest = 绕X -20° → 结果 = target_rest * 绕Y 30°
        let s10 = axis_quat("X", 10.0);
        let c40 = axis_quat("X", 40.0);
        let tneg20 = axis_quat("X", -20.0);
        // 实现“把局部轴 X 映到 Y”的基变换：共轭 B * rot(X,θ) * inv(B) = rot(B·X, θ)
        // 取 B = 绕Z 90°（把 X 轴转到 Y 轴）
        let b = axis_quat("Z", 90.0);
        let got = retarget_rotation(s10, c40, tneg20, b);
        let expect = quat_normalize(quat_mul(tneg20, axis_quat("Y", 30.0)));
        for i in 0..4 {
            assert!((got[i] - expect[i]).abs() < 1e-9, "got {got:?} expect {expect:?}");
        }
    }

    #[test]
    fn rejects_missing_source_joint() {
        let mut spec = identity_spec(&[("Hips", "Hips"), ("NoSuch", "Spine")]);
        spec.source_rest = vec![IDENTITY; 2];
        let e = retarget_bvh_to_rot_track(MINI_BVH.as_bytes(), &spec).unwrap_err();
        assert!(e.0.contains("找不到这些关节"), "{e:?}");
    }

    #[test]
    fn rejects_bad_spec_and_root_motion() {
        let mut spec = identity_spec(&[("Hips", "Hips")]);
        spec.root_motion = "world_position".into();
        assert!(retarget_bvh_to_rot_track(MINI_BVH.as_bytes(), &spec).is_err());

        let mut spec2 = identity_spec(&[("Hips", "Hips"), ("Spine1", "Spine")]);
        spec2.basis.pop();
        let e = retarget_bvh_to_rot_track(MINI_BVH.as_bytes(), &spec2).unwrap_err();
        assert!(e.0.contains("basis"), "{e:?}");
    }

    #[test]
    fn data_offset_is_stable_and_header_roundtrips() {
        let spec = identity_spec(&[("Hips", "Hips")]);
        let out = retarget_bvh_to_rot_track(MINI_BVH.as_bytes(), &spec).unwrap();
        let head = std::str::from_utf8(&out.bytes[..out.data_offset - 1]).unwrap();
        let v: serde_json::Value = serde_json::from_str(head).unwrap();
        assert_eq!(v["dataOffset"].as_u64().unwrap() as usize, out.bytes.len() - 3 * 16);
        assert_eq!(v["frameCount"].as_u64().unwrap(), 3);
        assert_eq!(v["durationMs"].as_u64().unwrap() as u32, out.duration_ms);
        assert_eq!(v["frameTimeSec"].as_f64().unwrap(), 0.03333333333333333);
        assert_eq!(v["fps"].as_f64().unwrap(), out.fps);
    }

    #[test]
    fn header_field_order_is_deterministic() {
        // 头是稳定序列化（BTreeMap 字典序），同一输入两次产出字节完全一样。
        let spec = identity_spec(&[("Hips", "Hips"), ("Spine1", "Spine"), ("LeftArm", "LeftUpperArm")]);
        let a = retarget_bvh_to_rot_track(MINI_BVH.as_bytes(), &spec).unwrap();
        let b = retarget_bvh_to_rot_track(MINI_BVH.as_bytes(), &spec).unwrap();
        assert_eq!(a.bytes, b.bytes);
    }

    #[test]
    fn spec_file_roundtrips_through_json() {
        let cfg = RetargetConfig {
            characters: HashMap::from([(
                "fish".to_string(),
                identity_spec(&[("Hips", "Hips"), ("Spine1", "Spine")]),
            )]),
        };
        let json = config_to_json(&cfg);
        let back = RetargetConfig::from_json(&json).expect("应按自己的输出读回");
        let s = back.for_character("fish").expect("fish 在表里");
        assert_eq!(s.joint_map.len(), 2);
        assert_eq!(s.joint_map[1], ("Spine1".into(), "Spine".into()));
        assert_eq!(s.root_motion, "in_place");
        assert_eq!(s.target_skeleton, "test");
        assert!(RetargetConfig::default().is_empty());
    }

    #[test]
    fn spec_file_rejects_bad_config() {
        let bad = r#"{ "characters": { "fish": { "targetSkeleton": "vrm:x", "targetSkeletonVersion": 1, "mappingVersion": 1, "jointMap": [["Hips","Hips"]], "sourceRest": [], "targetRest": [[0,0,0,1]], "basis": [[0,0,0,1]] } } }"#;
        let e = RetargetConfig::from_json(bad).unwrap_err();
        assert!(e.0.contains("sourceRest"), "{e:?}");
        // 未知根运动模式要拒绝
        let bad2 = r#"{ "characters": { "fish": { "targetSkeleton": "vrm:x", "targetSkeletonVersion": 1, "mappingVersion": 1, "rootMotion": "world_position", "jointMap": [["Hips","Hips"]], "sourceRest": [[0,0,0,1]], "targetRest": [[0,0,0,1]], "basis": [[0,0,0,1]] } } }"#;
        assert!(RetargetConfig::from_json(bad2).is_err(), "非 in_place 要拒收");
    }

    #[test]
    fn missing_spec_file_is_empty_not_error() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = RetargetConfig::load(&tmp.path().join("nope.json")).unwrap();
        assert!(cfg.is_empty());
    }
}
