//! 私信监听的**后台循环**。
//!
//! ⚠️⚠️ 2026-12-06 新增（复审发现，阻断 B13）：
//!    Rust 版 `/api/im/watch` 只是把 `watching = true` 写进内存，
//!    **没有任何后台任务真的去轮询**。证据很直接：`ticks` 永远是 0。
//!    后果：老大开了"盯着私信"，界面上显示"正在监听"，
//!    而实际上一条也不会来 —— 这是最坏的一种：**它说自己醒着，其实在睡**。
//!
//! 判据照旧 Node `im.mjs` 的 `startImWatch`：
//!   · 间隔下限 15 秒（太勤会被 B 站限流，且旧 Node 也是这个量级）；
//!   · 只在**未读总量上升**时才叫（`decide_notify` 已有，这里复用）；
//!   · 第一次拿到数字只当基线，不报警（否则一开监听就"有新消息"）；
//!   · 停掉就把 `watching` 置回 false，循环自己退出。
//!
//! ⚠️ 这个循环**不持有 bridge/state 锁跨 await**：每轮只在读写状态时短暂拿锁，
//!    否则一个卡住的 HTTP 请求会把整个服务锁死。

use crate::http_api::BiliState;
use chrono::Utc;
use serde_json::Value;
use std::time::Duration;

/// 拉一次未读数。
///
/// ⚠️ 三个字段名都要认（`total` / `data.unfollow_unread` / `data.total`）：
///    B 站这个接口在不同登录态下返回的形状不一样，只认一个会得到"永远是 0"。
async fn fetch_unread(st: &BiliState) -> Result<i64, String> {
    let url = format!(
        "{}/session_svr/v1/session_svr/single_unread",
        st.vc_base.trim_end_matches('/')
    );
    let r = st
        .bili_get(&url, 10)
        .await
        .map_err(|e| e.to_string())?;
    // ⚠️ 2026-12-06 修：必须先看状态码。
    //    `bili_get` 拿到非 2xx 也回 `Ok`（它只负责发请求），而下面那句
    //    `.unwrap_or(0)` 会把"解析失败"变成"未读 0 条" ——
    //    于是"连不上"在界面上长得跟"没有新消息"一模一样。这是最坏的那种：
    //    老大以为监听在守着，其实什么都没看到。
    let status = r.status();
    if !status.is_success() {
        return Err(format!("上游回 {}", status.as_u16()));
    }
    let v: Value = r.json().await.map_err(|e| format!("解析失败：{e}"))?;
    // 上游 `code != 0` 也是错误（比如未登录 -101），不能当成 0 条未读
    let code = v.get("code").and_then(|x| x.as_i64()).unwrap_or(0);
    if code != 0 {
        return Err(format!(
            "上游 code={code}（{}）",
            v.get("message").and_then(|x| x.as_str()).unwrap_or("")
        ));
    }
    let total = v
        .get("total")
        .and_then(|x| x.as_i64())
        .or_else(|| v.get("data").and_then(|d| d.get("unfollow_unread")).and_then(|x| x.as_i64()))
        .or_else(|| v.get("data").and_then(|d| d.get("total")).and_then(|x| x.as_i64()))
        .ok_or_else(|| "上游没给未读数字".to_string())?;
    Ok(total)
}

/// 起后台监听。进一次就够（内部自己循环，直到 `watching` 被置 false）。
///
/// 调用方：`api_im_watch` 在**首次**开启时 `tokio::spawn` 它一次。
/// 重复开启不会起第二个循环 —— 靠 `watching` 标志自己续命。
pub async fn run_watch_loop(st: BiliState) {
    loop {
        // ① 还开着吗？
        let (on, interval_ms) = {
            let g = st.watch.lock().unwrap();
            (g.watching, g.interval_ms.unwrap_or(60_000).max(15_000))
        };
        if !on {
            return;
        }

        // ② 拉一次未读
        let total = match fetch_unread(&st).await {
            Ok(t) => t,
            Err(e) => {
                // 拉失败**不算一次 tick**（否则"一直在失败"会看起来像"一直在跑"），
                // 只记 last_tick_at，下一轮再试。
                //
                // ⚠️ guard 必须在 `.await` 之前 drop —— 否则这个 future 不是 `Send`，
                //    `tokio::spawn` 直接编译失败（第一版就撞在这儿）。
                {
                    let mut g = st.watch.lock().unwrap();
                    g.last_tick_at = Some(Utc::now().to_rfc3339());
                    g.last_error = Some(e);
                }
                tokio::time::sleep(Duration::from_millis(interval_ms)).await;
                continue;
            }
        };

        // ③ 判要不要叫（与 `/api/im/check` 同一套判据，避免两处漂）
        let (prev, ticks) = {
            let mut g = st.watch.lock().unwrap();
            let prev = g.last_unread_total;
            g.last_unread_total = Some(total);
            g.ticks = g.ticks.saturating_add(1);
            g.last_tick_at = Some(Utc::now().to_rfc3339());
            // 这一轮拉成功了 ⇒ 清掉上一轮的错误，
            // 否则"曾经失败过一次"会永远挂在状态里
            g.last_error = None;
            (prev, g.ticks)
        };
        let d = crate::im::decide_notify(prev, total, false, true);
        if d.notify {
            let targets = {
                let g = st.watch.lock().unwrap();
                if g.targets.is_empty() {
                    vec!["boss".to_string()]
                } else {
                    g.targets.clone()
                }
            };
            let text = format!("B 站私信有 {} 条未读（第 {} 次巡检）", total, ticks);
            let resp = crate::im::notify_office(
                &st.client,
                &st.office_base,
                &st.data_root,
                &targets,
                &text,
                total,
            )
            .await;
            if resp.get("ok").and_then(|v| v.as_bool()) != Some(true) {
                let err = resp
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("办公室唤醒失败")
                    .to_string();
                let mut g = st.watch.lock().unwrap();
                g.last_error = Some(err);
            }
        }

        // ⑤ 睡到下轮
        tokio::time::sleep(Duration::from_millis(interval_ms)).await;
    }
}
