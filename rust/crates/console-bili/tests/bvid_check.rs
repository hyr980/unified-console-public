//! BV 号提取的单元测试。
//!
//! ⚠️ 这个函数的输入是**老大贴过来的东西**，什么都可能有：纯 BV 号、
//!   完整链接、带 `?p=2` 的链接、带一堆跟踪参数的分享链接。
//!    认不出来时它返回 None（调用方报"没给 BV 号"），
//!    而**认错**的后果更糟：会去查一个不存在的视频，报一个跟输入无关的错。

use console_bili::http_api::extract_bvid;

#[test]
fn 纯_BV_号直接认() {
    assert_eq!(extract_bvid("BV1xx411c7mD").as_deref(), Some("BV1xx411c7mD"));
    // 尾巴上多东西也要取前 12 位
    assert_eq!(extract_bvid("BV1xx411c7mD?p=2").as_deref(), Some("BV1xx411c7mD"));
}

#[test]
fn 完整链接里能抠出来() {
    let url = "https://www.bilibili.com/video/BV1xx411c7mD/?spm_id_from=333.1007";
    assert_eq!(extract_bvid(url).as_deref(), Some("BV1xx411c7mD"));
}

#[test]
fn 认不出来要返回_None_而不是瞎猜() {
    // 这些都不该被当成 BV 号 —— 认错会去查不存在的视频
    assert_eq!(extract_bvid(""), None);
    assert_eq!(extract_bvid("随便一句话"), None);
    assert_eq!(extract_bvid("https://example.com/video"), None);
    // 长度不够的 BV 前缀也不认
    assert_eq!(extract_bvid("BV123"), None);
}

#[test]
fn 两侧空白不影响() {
    assert_eq!(extract_bvid("  BV1xx411c7mD  ").as_deref(), Some("BV1xx411c7mD"));
}
