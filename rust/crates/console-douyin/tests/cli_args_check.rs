//! 抖音 CLI 参数映射的测试。
//!
//! ⚠️ 为什么必须有（复审阻断 B12）：Rust 版原来除 6 个白名单外，
//!    **一律把 URL 路径当参数、请求体整个丢掉**。后果是
//!    `search_all {keyword:"猫"}` 变成一个 CLI 不认识的命令：
//!    报错还算好，有些会静默返回空 —— 调用方以为"没搜到"。
//!
//! 判据：**同一组入参，必须翻出与旧 Node `appendFlags` 完全相同的参数表**。
//! 这些断言是照着 `backend/douyin/server.mjs` 的 switch 一条条抄下来的，
//! 改代码时如果把它们改绿而不是改对，就等于自欺。

use console_douyin::http_api::build_cli_args;
use serde_json::json;

/// 只看参数，不看超时
fn args_of(op: &str, body: serde_json::Value) -> Vec<String> {
    build_cli_args(op, &body).0
}

#[test]
fn 搜索带上关键词与分页() {
    let a = args_of(
        "search_video",
        json!({ "keyword": "猫", "count": 20, "offset": 0, "sortType": "time" }),
    );
    assert_eq!(
        a,
        vec!["search", "video", "--keyword", "猫", "--count", "20", "--offset", "0", "--sort-type", "time"]
    );
}

#[test]
fn 搜索子类型各自对应() {
    // 四个 op 落到四个不同的子命令，错一个就是搜错东西
    assert_eq!(args_of("search_all", json!({})), vec!["search", "all"]);
    assert_eq!(args_of("search_video", json!({})), vec!["search", "video"]);
    assert_eq!(
        args_of("search_image_text", json!({})),
        vec!["search", "image-text"]
    );
    assert_eq!(args_of("search_users", json!({})), vec!["search", "users"]);
}

#[test]
fn 空值不追加参数() {
    // 空串/None/缺键都不该产生 `--flag ""` —— CLI 会把空串当成有效参数值
    let a = args_of("search_video", json!({ "keyword": "", "count": null }));
    assert_eq!(a, vec!["search", "video"], "空值被当成参数了：{a:?}");
}

#[test]
fn 布尔真才追加() {
    let with = args_of("video_upload", json!({ "dryRun": true, "file": "a.mp4" }));
    assert_eq!(with, vec!["video", "upload", "--file", "a.mp4", "--dry-run"]);

    let without = args_of("video_upload", json!({ "dryRun": false, "file": "a.mp4" }));
    assert_eq!(
        without,
        vec!["video", "upload", "--file", "a.mp4"],
        "dryRun=false 不该追加：{without:?}"
    );
}

#[test]
fn 两个键映射到同一个flag() {
    // `videoId` 和 `itemId` 都映射到 `--video-id`（旧 Node 就是这么写的：
    // 不同调用方习惯不同名字，但 CLI 只认一个 flag）
    let a = args_of("video_get", json!({ "itemId": "123" }));
    assert_eq!(a, vec!["video", "get", "--video-id", "123"]);

    // 分页的两个别名同理
    let c = args_of("comment_list", json!({ "count": 10 }));
    assert_eq!(c, vec!["comment", "list", "--page-size", "10"]);
}

#[test]
fn 写操作超时给足() {
    // ⚠️ 上传/发布要传大文件，45 秒不够。这条断言防的是
    //    "以后有人把超时统一成 45 秒"——那会让上传在中途被掐，且报"超时"而非"文件太大"。
    assert_eq!(build_cli_args("video_upload", &json!({})).1, 180_000);
    assert_eq!(build_cli_args("video_publish", &json!({})).1, 180_000);
    assert_eq!(build_cli_args("video_upload_image", &json!({})).1, 90_000);
    // 读操作给 45 秒
    assert_eq!(build_cli_args("video_list", &json!({})).1, 45_000);
    // 登录态检查快一些
    assert_eq!(build_cli_args("auth_logout", &json!({})).1, 30_000);
}

#[test]
fn 登录态四个操作() {
    assert_eq!(args_of("auth_status", json!({})), vec!["auth", "status"]);
    assert_eq!(
        args_of("auth_login_begin", json!({})),
        vec!["auth", "login", "--begin"]
    );
    // force 只在显式给真值时才加
    assert_eq!(
        args_of("auth_login_begin", json!({ "force": true })),
        vec!["auth", "login", "--begin", "--force"]
    );
    assert_eq!(
        args_of("auth_login_begin", json!({ "force": false })),
        vec!["auth", "login", "--begin"]
    );
    assert_eq!(args_of("auth_logout", json!({})), vec!["auth", "logout"]);
}

#[test]
fn 用户与历史按前缀拆子命令() {
    assert_eq!(
        args_of("user_follower_count", json!({})),
        vec!["user", "follower-count"]
    );
    assert_eq!(
        args_of("user_likes", json!({ "count": 5 })),
        vec!["user", "likes", "--count", "5"]
    );
    assert_eq!(
        args_of("history_video", json!({ "startTime": 100, "endTime": 200 })),
        vec!["history", "video", "--start-time", "100", "--end-time", "200"]
    );
    assert_eq!(
        args_of("history_search", json!({})),
        vec!["history", "search"]
    );
}

#[test]
fn 数字参数转成字符串() {
    // JSON 数字要能当 CLI 参数（CLI 只吃字符串）
    let a = args_of("video_list", json!({ "count": 20, "cursor": 0 }));
    assert_eq!(a, vec!["video", "list", "--count", "20", "--cursor", "0"]);
}

#[test]
fn 认不出的op不瞎拼参数() {
    // 兜底：下划线转连字符，但**不把请求体拼进去** ——
    // 瞎拼只会让 CLI 报一个跟原因无关的错
    let a = args_of("some_new_thing", json!({ "keyword": "不该出现" }));
    assert_eq!(a, vec!["some-new-thing"]);
    assert!(!a.iter().any(|x| x.contains("不该出现")), "请求体漏进去了：{a:?}");
}
