//! 局域网接入鉴权与请求分级。
//!
//! # 为什么需要这一层
//!
//! 这个进程原本**只绑回环**（`lib.rs` 的 `BIND_HOST` 有长注释解释过：它没有鉴权面，
//! 绑 `0.0.0.0` 等于把花园控制权交给整个局域网）。阶段 B 要开局域网给 VR 头显连，
//! 那条注释的前提就变了 ⇒ 必须先把这个鉴权面建起来，再允许监听地址跟着 `lanEnabled` 走。
//!
//! # 三层分级
//!
//! | 来源 | 能访问什么 |
//! | --- | --- |
//! | 本机 `127.0.0.1` / `::1` | **全部**（含 `/v1/debug/*`、改 `lanEnabled`） |
//! | 局域网，未握手 | 只有 `GET /healthz` 和 `POST /v1/scene/connect` |
//! | 局域网，已握手 | `/v1/scene/*`、`/v1/read`、`/v1/write`、呼叫/停播、`GET/POST /v1/config/switches`、`GET/POST /v1/config/voices` |
//!
//! 已握手的局域网客户端**禁止**两件事：
//! 1. 改 `lanEnabled`（否则任何一台被放行的机器都能把花园再开放给更多机器 —— 权限自我扩张）；
//! 2. 访问 `/v1/debug/*`（那一整套能伪造玩家在场、凭空让角色开口，是**本机调试专用**）。
//!
//! # 令牌怎么给
//!
//! 只在 `POST /v1/scene/connect` 的**响应**里下发（见 `SceneConnectResponse::vr_token`）。
//! 这是唯一的握手点；另开一个 `/v1/auth` 就等于多一个未鉴权的令牌发放口。
//!
//! ⚠️ **绑定的是「IP + 令牌」这一对**，不是只认令牌：
//!    只认令牌的话，令牌一旦泄露（截图、日志、局域网嗅探），任何机器都能冒充。
//!    只认 IP 的话，同一网段换台机器就进来了。两者都要。
//!
//! ⚠️ 重连**换发新令牌并作废旧令牌**：旧令牌可能来自另一台机器，
//!    「这台机器重连过」不该让旧令牌一直有效。

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;

/// 请求来自哪个信任域。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// 本机回环。全放行。
    Loopback,
    /// 局域网。要过 IP + 令牌双匹配。
    Lan,
}

/// 一个已握手的 VR 客户端。
#[derive(Debug, Clone)]
struct VrSession {
    /// 绑定时用的令牌。
    token: String,
    /// 握手时刻（毫秒）。
    bound_at_ms: u64,
    /// 绑定的场景实例。令牌只对这一个实例有效 ——
    /// 换一个花园实例等于换一场活动，旧凭据不该通用。
    scene_run_id: String,
}

/// 鉴权器。**全部状态都在内存**，不落盘。
///
/// # 为什么不落盘
///
/// 令牌是「这次连接有效」的短期凭据。落盘之后进程重启，旧令牌还在（会话已经没了），
/// 于是出现「一个早该失效的令牌能进新会话」——这是最难察觉的一类越权。
/// 进程重启 ⇒ 所有客户端必须重新握手，这是**正确**的行为。
pub struct LanAuth {
    /// 按客户端 IP 索引。**一台机器一个会话**：
    /// 同一台机器再握手一次就是换发（旧的直接作废），不会有两条并存。
    sessions: Mutex<HashMap<IpAddr, VrSession>>,
}

/// 独占绑定尝试的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindOutcome {
    /// 绑定成功，携带新令牌。
    Bound(String),
    /// 已有**另一台**局域网机器占着，拒绝。
    ///
    /// ⚠️ 这是阶段 B 二审 P0-3 的核心：原来 `POST /v1/scene/connect` 永远放行，
    ///    局域网里第二台陌生设备打一次就能领到合法令牌，操控花园和 PC 开关。
    ///    老大要的是「只认这台连过来的 VR，局域网其他设备通通 403」。
    OccupiedBy(IpAddr),
    /// 操作系统 CSPRNG（`getrandom`）失败，拒绝签发可预测令牌。
    RngError(String),
}

impl Default for LanAuth {
    fn default() -> Self {
        Self::new()
    }
}

impl LanAuth {
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// 判来源。`SocketAddr` 由 axum 的 `ConnectInfo` 给。
    ///
    /// ⚠️ 只认**字面回环**（`127.0.0.0/8` 与 `::1`），不做任何"内网也算本机"的推导。
    ///    这台机器上的任何非回环地址（哪怕是自己网卡上的 `192.168.x.x`）都走局域网规则 ——
    ///    因为流量确实经了网络栈，无法证明"是本机上的人点的"。
    pub fn origin_of(addr: &SocketAddr) -> Origin {
        if addr.ip().is_loopback() {
            Origin::Loopback
        } else {
            Origin::Lan
        }
    }

    /// 握手：给这个 IP 绑一个新令牌，作废它原有的。
    ///
    /// 返回新令牌。`now_ms` 由调用方给（便于测试控制时间）。
    ///
    /// ⚠️ 这个方法**不做独占检查**（它只是"给这个 IP 换发"）。要独占语义请用
    ///    [`Self::bind_exclusive`]。两者语义必须分开：混成一个会让"重连换发"
    ///    和"首次绑定"分不清，而重连被拒是绝对不能发生的（VR 断线重连是常态）。
    pub fn bind(&self, ip: IpAddr, scene_run_id: impl Into<String>, now_ms: u64) -> String {
        let token = self
            .new_token()
            .expect("getrandom 失败，无法安全签发 vrToken");
        let session = VrSession {
            token: token.clone(),
            bound_at_ms: now_ms,
            scene_run_id: scene_run_id.into(),
        };
        let mut map = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
        map.insert(ip, session);
        token
    }

    /// 独占绑定：同一时刻只允许**一台**局域网设备持有令牌。
    ///
    /// # 规则（阶段 B 二审 P0-3）
    ///
    /// - 当前没人绑 ⇒ 绑上，发令牌。
    /// - 当前绑的就是这个 IP ⇒ **换发新令牌**（重连，作废旧令牌）。
    ///   这条必须放行：VR 头显断线重连是常态，拒掉会让用户"什么都没改就连不上了"。
    /// - 当前绑的是**别的** IP ⇒ 拒绝，返回 `OccupiedBy(占位者)`。
    ///
    /// # 为什么原来那样是安全缺口
    ///
    /// 原来 `POST /v1/scene/connect` 永远放行、且 sessions 是多值 map：
    /// 局域网里任何一台设备打一次就能领到合法令牌，然后操控花园和 PC 开关。
    /// 那等于"鉴权只挡住了不懂 HTTP 的人"。
    pub fn bind_exclusive(
        &self,
        ip: IpAddr,
        scene_run_id: impl Into<String>,
        now_ms: u64,
    ) -> BindOutcome {
        // ⚠️ 2026-12-15 评审 H2 修：占位判断、换发与写入必须在**同一把锁**里原子完成。
        //    原实现先在块内拿锁检查「有没有别的 IP」，drop 锁后再调 self.bind() 重新拿锁写入；
        //    两个不同局域网 IP 并发握手时，双方都能在对方写入前通过检查，于是两台设备同时
        //    拿到合法 vrToken，打破「单台 VR 独占」的不变量，也破坏 holder()/release() 的单键假设。
        let scene_run_id = scene_run_id.into();
        let mut map = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((holder, _)) = map.iter().find(|(k, _)| **k != ip) {
            return BindOutcome::OccupiedBy(*holder);
        }
        // 同一 IP 重连 / 首次绑定，都走换发。
        let token = match self.new_token() {
            Ok(t) => t,
            Err(e) => return BindOutcome::RngError(e),
        };
        map.insert(
            ip,
            VrSession {
                token: token.clone(),
                bound_at_ms: now_ms,
                scene_run_id,
            },
        );
        BindOutcome::Bound(token)
    }

    /// 释放绑定。返回原本绑着的 IP（没有就 `None`）。
    ///
    /// ⚠️ 返回 IP 而不是 `bool`：调用方要据此决定"要不要把位置权威切回沙盘"，
    ///    以及日志里写清是解绑了谁。
    pub fn release(&self) -> Option<IpAddr> {
        let mut map = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
        let ip = map.keys().next().copied();
        map.clear();
        ip
    }

    /// 当前占位的那个 IP（没有就 `None`）。
    pub fn holder(&self) -> Option<IpAddr> {
        self.sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .keys()
            .next()
            .copied()
    }

    /// 校验一个局域网请求：IP 必须已绑定，且令牌要**等于**绑定时发的那个。
    ///
    /// `bearer_or_header` 是调用方从 `X-VR-Token` 或 `Authorization: Bearer` 里
    /// 取出来的原值（`Bearer ` 前缀已经剥掉）。空串视为没给。
    ///
    /// 返回 `Err(人话)` 说明拒绝原因，调用方直接拼 403 回包。
    pub fn verify(
        &self,
        ip: IpAddr,
        token: &str,
        scene_run_id: Option<&str>,
    ) -> Result<(), String> {
        let token = token.trim();
        if token.is_empty() {
            return Err("局域网请求缺少 X-VR-Token（先 POST /v1/scene/connect 握手取令牌）".into());
        }
        let map = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
        let Some(s) = map.get(&ip) else {
            return Err(format!(
                "{ip} 还没有握手过；先 POST /v1/scene/connect（本机回环不受此限制）"
            ));
        };
        if !constant_time_eq(&s.token, token) {
            return Err("X-VR-Token 与该 IP 绑定的令牌不一致".into());
        }
        // 令牌绑定了场景实例。带着 A 场的令牌去动 B 场要拒 ——
        // 否则"换一场活动"这个边界就没有了。
        if let Some(want) = scene_run_id {
            if !want.is_empty() && want != s.scene_run_id {
                return Err(format!(
                    "该令牌绑定的是场景 {}，不是 {want}",
                    s.scene_run_id
                ));
            }
        }
        Ok(())
    }

    /// 解绑（测试与"VR 主动断开"用）。
    pub fn unbind(&self, ip: &IpAddr) {
        let mut map = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
        map.remove(ip);
    }

    /// 已绑定的客户端数（`/v1/status` 回显用）。
    pub fn bound_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len()
    }

    /// `bind` 时刻（毫秒）。没绑过返回 `None`。
    pub fn bound_at_ms(&self, ip: &IpAddr) -> Option<u64> {
        self.sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(ip)
            .map(|s| s.bound_at_ms)
    }

    /// 生一个新令牌。
    ///
    /// 形状：`vr-<32位十六进制>`，由 **128-bit 密码学随机源**（`getrandom`，操作系统 CSPRNG）生成。
    ///
    /// ⚠️ 2026-12-15 评审 L2 修：原实现是 `vr-{nanos:x}{ipmix:x}-{n}`（时间戳 + IP 混合 +
    ///    自增序号），不是密码学随机源；同一出口或可推测连接时间窗口下可预测性偏高。
    ///    令牌虽然还绑源 IP，但既然要不可猜就该用真随机源。
    fn new_token(&self) -> Result<String, String> {
        let mut bytes = [0u8; 16];
        // getrandom 是 OS 提供的密码学随机源；失败时直接报错，拒绝退回可预测令牌。
        if let Err(e) = getrandom::getrandom(&mut bytes) {
            tracing::error!("getrandom 失败，拒绝签发 vrToken：{e}");
            return Err(format!("安全随机数生成失败，无法签发 vrToken：{e}"));
        }
        let mut s = String::with_capacity(3 + 32);
        s.push_str("vr-");
        for b in bytes.iter() {
            use std::fmt::Write as _;
            let _ = write!(&mut s, "{b:02x}");
        }
        Ok(s)
    }
}

/// 定长比较，避免用 `==` 时因提前返回泄露"前几位对了"。
///
/// ⚠️ 这里**不追求**抵抗旁路攻击的严格实现（令牌本来就不是密码），
///    但用 `==` 比较字符串是明确的坏习惯，而且改起来零成本。
fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// 一条路由的**最低**权限要求。
///
/// 用枚举而不是在 handler 里各判一次：路由表是**唯一**能一眼看完"谁能访问什么"
/// 的地方。散在 8 个 handler 里的判断，加第 9 条路由时必然漏。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutePolicy {
    /// 谁都行（`/healthz`）。
    Public,
    /// 谁都能试，但**成功后必须换令牌**（`POST /v1/scene/connect`）。
    Handshake,
    /// 回环，或者已握手的局域网客户端。
    LoopbackOrVr,
    /// **仅回环**（`/v1/debug/*`、改 `lanEnabled`）。
    LoopbackOnly,
}

/// 路径 → 权限要求。
///
/// ⚠️ 匹配顺序有意义：`/v1/config/switches` 要看**方法**（GET 放行、POST 里若带
///    `lanEnabled` 则拒），所以它在 [`guard`] 里单独处理，不在这里按路径一刀切。
pub fn policy_for(method: &str, path: &str) -> RoutePolicy {
    // 探针：supervisor 靠它判就绪，必须无鉴权（它从本机打，但也别让它依赖这点）。
    if path == "/healthz" {
        return RoutePolicy::Public;
    }
    // 握手点本身当然不能要求已握手。
    if path == "/v1/scene/connect" && method == "POST" {
        return RoutePolicy::Handshake;
    }
    // 调试面与本机 2D 沙盘快照：本机专用（含全员坐标、玩家手牌与宿主绑定态）。
    if path.starts_with("/v1/debug/") || path == "/v1/sandbox/state" {
        return RoutePolicy::LoopbackOnly;
    }
    // 其余一切都要过（下面 `LoopbackOrVr`）。
    //
    // ⚠️ 用**白名单式**的默认拒绝思路：这里返回的不是"放行"，而是
    //    "回环 or 已握手"。也就是说新加一条路由默认就**不是公开的**。
    //    反过来的写法（列出要保护的路由、其余放行）会让每条新路由默认裸奔。
    RoutePolicy::LoopbackOrVr
}

/// 从请求头里取令牌。`X-VR-Token` 优先，其次 `Authorization: Bearer`。
///
/// 两种都认的理由：Unity 侧的 HTTP 客户端对自定义头的支持不一，
/// 而 `Authorization` 是通用做法。只认一种就会出现"某个引擎版本连不上"。
pub fn token_from_headers(x_vr_token: Option<&str>, authorization: Option<&str>) -> String {
    if let Some(t) = x_vr_token {
        let t = t.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    if let Some(a) = authorization {
        let a = a.trim();
        // 大小写不敏感：`Bearer` / `bearer` 都见过。
        if a.len() >= 7 && a[..7].eq_ignore_ascii_case("bearer ") {
            return a[7..].trim().to_string();
        }
        // 没带 scheme 的裸令牌也收（有些客户端就是这么发的）。
        if !a.is_empty() && !a.contains(' ') {
            return a.to_string();
        }
    }
    String::new()
}

// ---------------------------------------------------------------------------
// 路由守卫：把 policy 真正接到请求上
// ---------------------------------------------------------------------------

/// 鉴权判定的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// 放行。
    Allow,
    /// 拒绝。`status` 是 401（没给令牌，要指路）或 403（给了但不匹配/权限不够）。
    Deny { status: u16, message: String },
}

/// 判一次请求该不该放行。
///
/// # 这是鉴权的**唯一执行点**
///
/// [`policy_for`] 只说"这条路要什么权限"，这个函数才真正判。分开的理由：
/// policy 是纯函数（每条路由都能单测），judge 要拿 `LanAuth` 做比对。
/// 合在一起，路由分级就没法脱离实例测试了。
///
/// ⚠️ 局域网分支**必须带上 IP**：令牌是绑 IP 的，只比对令牌字符串的话，
///    一台机器的令牌泄露（截图、日志）就等于所有机器都能进。
///    所以这里要 `src_ip`，不是可选的"顺便看看"。
/// 判断 `Host` 头的主机部分是否为本机回环（兼容可选端口）。
fn is_loopback_host(host: &str) -> bool {
    let h = host.trim();
    if h.is_empty() {
        return false;
    }
    let name = if let Some(rest) = h.strip_prefix('[') {
        match rest.split_once(']') {
            Some((addr, port)) => {
                if !port.is_empty() && !port.starts_with(':') {
                    return false;
                }
                addr
            }
            None => return false,
        }
    } else if h.matches(':').count() == 1 {
        h.split_once(':').map(|(a, _)| a).unwrap_or(h)
    } else {
        h
    };
    name.eq_ignore_ascii_case("localhost")
        || name == "127.0.0.1"
        || name == "::1"
}

/// 判断浏览器 `Origin` 头是否为本机回环或 Tauri 桌面前端来源。
fn is_allowed_loopback_origin(origin: &str) -> bool {
    let o = origin.trim();
    if o.is_empty() || o.eq_ignore_ascii_case("null") {
        return false;
    }
    let host = if let Some(rest) = o.strip_prefix("http://") {
        rest
    } else if let Some(rest) = o.strip_prefix("https://") {
        rest
    } else if let Some(rest) = o.strip_prefix("tauri://") {
        rest
    } else {
        return false;
    };
    let authority = host.split('/').next().unwrap_or(host);
    is_loopback_host(authority) || authority.eq_ignore_ascii_case("tauri.localhost")
}

/// 本机回环请求防陌生网页跨站（Origin）与 DNS rebinding（Host）。
///
/// 缺失 `Host` 或 `Origin` 视为非浏览器本机客户端（UC 后端 / Unity / 单元测试），保持免认证放行。
pub fn check_loopback_browser_headers(host: Option<&str>, origin: Option<&str>) -> Result<(), String> {
    if let Some(h) = host {
        if !is_loopback_host(h) {
            return Err(format!("拒绝异常 Host 头的本机请求：{h}"));
        }
    }
    if let Some(o) = origin {
        if !is_allowed_loopback_origin(o) {
            return Err(format!("拒绝来自非本机网页 Origin 的请求：{o}"));
        }
    }
    Ok(())
}

pub fn judge(
    auth: &LanAuth,
    policy: RoutePolicy,
    origin: Origin,
    src_ip: IpAddr,
    path: &str,
    token: &str,
) -> Verdict {
    judge_for_scene(auth, policy, origin, src_ip, path, token, None)
}

/// 带可选 `scene_run_id` 的鉴权判定：局域网请求携带场景上下文时校验 `vrToken` 归属。
pub fn judge_for_scene(
    auth: &LanAuth,
    policy: RoutePolicy,
    origin: Origin,
    src_ip: IpAddr,
    path: &str,
    token: &str,
    scene_run_id: Option<&str>,
) -> Verdict {
    match policy {
        // 公开面：探针与握手口。
        RoutePolicy::Public | RoutePolicy::Handshake => Verdict::Allow,
        RoutePolicy::LoopbackOnly => {
            if origin == Origin::Loopback {
                Verdict::Allow
            } else {
                Verdict::Deny {
                    status: 403,
                    message: format!("{path} 仅限本机访问（它能伪造现场，不能从局域网调）"),
                }
            }
        }
        RoutePolicy::LoopbackOrVr => {
            if origin == Origin::Loopback {
                return Verdict::Allow;
            }
            if token.trim().is_empty() {
                // 401 而不是 403：这两种状态码在这件事上语义不同，
                // 401 = "你还没证明自己是谁，去握手"，403 = "你证明了，但不够格"。
                return Verdict::Deny {
                    status: 401,
                    message: format!(
                        "{path} 需要 X-VR-Token：先 POST /v1/scene/connect 握手取令牌"
                    ),
                };
            }
            match auth.verify(src_ip, token, scene_run_id) {
                Ok(()) => Verdict::Allow,
                Err(e) => Verdict::Deny {
                    status: 403,
                    message: e,
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn lan_ip() -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50))
    }
    fn other_ip() -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 51))
    }

    #[test]
    fn loopback_is_recognized_for_both_families() {
        let v4: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        let v4b: SocketAddr = "127.9.9.9:5000".parse().unwrap();
        let v6: SocketAddr = "[::1]:5000".parse().unwrap();
        let lan: SocketAddr = "192.168.1.5:5000".parse().unwrap();
        assert_eq!(LanAuth::origin_of(&v4), Origin::Loopback);
        assert_eq!(
            LanAuth::origin_of(&v4b),
            Origin::Loopback,
            "整个 127/8 都是回环"
        );
        assert_eq!(LanAuth::origin_of(&v6), Origin::Loopback);
        assert_eq!(LanAuth::origin_of(&lan), Origin::Lan);
    }

    /// **本机网卡上的非回环地址也算局域网。**
    ///
    /// 这条守的是"因为它是本机地址所以放行"这种想当然。流量经了网络栈
    /// 就无法证明是本机上的人点的，按局域网规则走才是对的。
    #[test]
    fn own_lan_ip_still_counts_as_lan() {
        let own: SocketAddr = "192.168.1.50:5000".parse().unwrap();
        assert_eq!(
            LanAuth::origin_of(&own),
            Origin::Lan,
            "本机网卡地址不享受回环待遇"
        );
    }

    #[test]
    fn handshake_issues_a_token_and_verifies_it() {
        let auth = LanAuth::new();
        let tok = auth.bind(lan_ip(), "garden-1", 1000);
        assert!(!tok.is_empty());
        assert!(auth.verify(lan_ip(), &tok, Some("garden-1")).is_ok());
    }

    /// 没握手过的 IP 必须被拒，且报错要告诉它怎么做（不是干巴巴的 403）。
    #[test]
    fn unbound_ip_is_rejected_with_actionable_message() {
        let auth = LanAuth::new();
        let err = auth.verify(lan_ip(), "whatever", None).unwrap_err();
        assert!(err.contains("/v1/scene/connect"), "报错要指路：{err}");
    }

    #[test]
    fn missing_token_is_rejected() {
        let auth = LanAuth::new();
        auth.bind(lan_ip(), "garden-1", 1000);
        let err = auth.verify(lan_ip(), "", None).unwrap_err();
        assert!(err.contains("X-VR-Token"));
    }

    /// **令牌绑 IP**：拿 A 机器的令牌从 B 机器发必须被拒。
    ///
    /// 这条守的是"只认令牌不认 IP"的实现错误。只认令牌的话，
    /// 令牌一泄露（截图/日志）任何机器都能进。
    #[test]
    fn token_is_bound_to_the_ip_that_handshook() {
        let auth = LanAuth::new();
        let tok = auth.bind(lan_ip(), "garden-1", 1000);
        assert!(auth.verify(lan_ip(), &tok, None).is_ok());
        let err = auth.verify(other_ip(), &tok, None).unwrap_err();
        assert!(
            err.contains("还没有握手"),
            "换个 IP 用同一个令牌必须被拒：{err}"
        );
    }

    #[test]
    fn wrong_token_for_bound_ip_is_rejected() {
        let auth = LanAuth::new();
        auth.bind(lan_ip(), "garden-1", 1000);
        let err = auth.verify(lan_ip(), "vr-deadbeef-0", None).unwrap_err();
        assert!(err.contains("不一致"));
    }

    /// **重连换发新令牌，旧的立刻作废。**
    ///
    /// 旧令牌可能是从别的机器拷过来的，不能因为这台机器重连过就一直有效。
    #[test]
    fn rehandshake_invalidates_the_previous_token() {
        let auth = LanAuth::new();
        let old = auth.bind(lan_ip(), "garden-1", 1000);
        let new = auth.bind(lan_ip(), "garden-1", 2000);
        assert_ne!(old, new);
        assert!(
            auth.verify(lan_ip(), &old, None).is_err(),
            "旧令牌必须立刻失效"
        );
        assert!(auth.verify(lan_ip(), &new, None).is_ok());
    }

    /// 令牌绑场景：拿 A 场的令牌动 B 场要被拒。
    #[test]
    fn token_is_scoped_to_its_scene() {
        let auth = LanAuth::new();
        let tok = auth.bind(lan_ip(), "garden-1", 1000);
        assert!(auth.verify(lan_ip(), &tok, Some("garden-2")).is_err());
        // 不带场景时不做这项检查（`/v1/status` 这类请求就没有场景上下文）
        assert!(auth.verify(lan_ip(), &tok, None).is_ok());
    }

    #[test]
    fn unbind_makes_the_token_useless() {
        let auth = LanAuth::new();
        let tok = auth.bind(lan_ip(), "garden-1", 1000);
        auth.unbind(&lan_ip());
        assert!(auth.verify(lan_ip(), &tok, None).is_err());
        assert_eq!(auth.bound_count(), 0);
    }

    #[test]
    fn tokens_are_not_predictable_by_sequence() {
        let auth = LanAuth::new();
        let a = auth.bind(lan_ip(), "g", 1);
        let b = auth.bind(other_ip(), "g", 2);
        assert_ne!(a, b);
        // 不能是纯序号：连号的令牌按顺序试就能进。
        assert!(a.len() > 8 && b.len() > 8, "令牌太短了：{a} / {b}");
    }

    // ── 路由分级 ──────────────────────────────────────────────────────

    #[test]
    fn healthz_is_public() {
        assert_eq!(policy_for("GET", "/healthz"), RoutePolicy::Public);
    }

    #[test]
    fn connect_is_the_only_handshake_point() {
        assert_eq!(
            policy_for("POST", "/v1/scene/connect"),
            RoutePolicy::Handshake
        );
        // GET connect 不存在，但它不该被当成握手口
        assert_eq!(
            policy_for("GET", "/v1/scene/connect"),
            RoutePolicy::LoopbackOrVr
        );
    }

    /// **调试面一律仅回环。** 这一整套能伪造玩家在场。
    #[test]
    fn debug_routes_are_loopback_only() {
        for p in [
            "/v1/debug/presence",
            "/v1/debug/player-speech",
            "/v1/debug/events",
            "/v1/debug/anything-else",
        ] {
            assert_eq!(policy_for("POST", p), RoutePolicy::LoopbackOnly, "{p}");
        }
    }

    /// **默认不是公开的**：没列举过的路由会落到「回环 or 已握手」。
    ///
    /// 这条守的是白名单思路。反过来的写法会让每条新路由默认裸奔。
    #[test]
    fn unknown_routes_default_to_protected_not_public() {
        for p in [
            "/v1/read",
            "/v1/write",
            "/v1/config/voices",
            "/v1/scene/events",
            "/v1/something-added-later",
        ] {
            assert_eq!(policy_for("POST", p), RoutePolicy::LoopbackOrVr, "{p}");
        }
    }

    // ── 令牌提取 ──────────────────────────────────────────────────────

    #[test]
    fn token_comes_from_either_header() {
        assert_eq!(token_from_headers(Some("abc"), None), "abc");
        assert_eq!(token_from_headers(None, Some("Bearer abc")), "abc");
        assert_eq!(
            token_from_headers(None, Some("bearer abc")),
            "abc",
            "大小写不敏感"
        );
        assert_eq!(token_from_headers(None, Some("abc")), "abc", "裸令牌也收");
        assert_eq!(token_from_headers(None, None), "");
        assert_eq!(token_from_headers(Some("  "), None), "", "空白视为没给");
    }

    #[test]
    fn x_vr_token_takes_precedence_over_authorization() {
        assert_eq!(
            token_from_headers(Some("from-x"), Some("Bearer from-auth")),
            "from-x"
        );
    }

    #[test]
    fn constant_time_eq_works_for_equal_and_unequal() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "ab"));
        assert!(constant_time_eq("", ""));
    }

    #[test]
    fn loopback_browser_headers_block_dns_rebinding_and_stranger_origins() {
        assert!(check_loopback_browser_headers(None, None).is_ok());
        assert!(check_loopback_browser_headers(Some("127.0.0.1:8788"), None).is_ok());
        assert!(check_loopback_browser_headers(Some("localhost:5173"), Some("http://localhost:5173")).is_ok());
        assert!(check_loopback_browser_headers(Some("[::1]:8788"), Some("http://[::1]:5173")).is_ok());
        assert!(check_loopback_browser_headers(Some("127.0.0.1:8788"), Some("http://tauri.localhost")).is_ok());
        assert!(check_loopback_browser_headers(Some("127.0.0.1:8788"), Some("tauri://localhost")).is_ok());
        assert!(check_loopback_browser_headers(Some("evil.example:8788"), None).is_err());
        assert!(check_loopback_browser_headers(Some("127.0.0.1:8788"), Some("https://evil.example")).is_err());
        assert!(check_loopback_browser_headers(Some("127.0.0.1:8788"), Some("null")).is_err());
    }

    #[test]
    fn judge_for_scene_rejects_mismatched_scene_token() {
        let auth = LanAuth::new();
        let tok = auth.bind(lan_ip(), "garden-a", 1000);
        let ok = judge_for_scene(
            &auth,
            RoutePolicy::LoopbackOrVr,
            Origin::Lan,
            lan_ip(),
            "/v1/assets/a",
            &tok,
            Some("garden-a"),
        );
        assert_eq!(ok, Verdict::Allow);
        let denied = judge_for_scene(
            &auth,
            RoutePolicy::LoopbackOrVr,
            Origin::Lan,
            lan_ip(),
            "/v1/assets/a",
            &tok,
            Some("garden-b"),
        );
        assert!(matches!(denied, Verdict::Deny { status: 403, .. }));
    }
}
