//! 画板 SVG → PNG 贴图渲染。
//!
//! 2026-12-19：画板写入只落 svg 文本时，服务端负责把它栅格化成 PNG，
//! 供 Unity 的 `NW_SVG_Board_Canvas` 当 `baseColorTexture` 贴图用。
//!
//! 设计要点：
//! - 纯内存渲染，不落盘；调用方拿到字节后走 store 的 image 资源落盘。
//! - 尺寸上限 `MAX_PIXELS_PER_SIDE`，防止超大 svg 把内存吃爆（Unity 画布 256 级足够）。
//! - svg 解析/渲染失败返回 Err(String)，调用方决定是否降级（不阻塞画板写入）。
//! - 字体：画板文字需要系统字体，用 usvg 的 system-fonts 特性加载一次（懒加载缓存）。

use resvg::usvg;
use std::sync::{Arc, OnceLock};

/// 单边最大像素（超过按比例缩到上限）。画板贴图 256~1024 级都够用。
const MAX_PIXELS_PER_SIDE: u32 = 1024;

/// 懒加载一次系统字体库并缓存（进程内共享）。
fn cached_system_fonts() -> Arc<resvg::usvg::fontdb::Database> {
    static DB: OnceLock<Arc<resvg::usvg::fontdb::Database>> = OnceLock::new();
    DB.get_or_init(|| {
        let mut db = resvg::usvg::fontdb::Database::new();
        db.load_system_fonts();
        Arc::new(db)
    })
    .clone()
}

/// 把 SVG 文本渲染成 PNG 字节。
///
/// 返回 `Ok(png_bytes)`；空 svg 或解析/渲染失败返回 `Err(原因)`。
pub fn render_svg_to_png(svg: &str) -> Result<Vec<u8>, String> {
    let trimmed = svg.trim();
    if trimmed.is_empty() {
        return Err("svg 为空".to_string());
    }

    let mut opt = usvg::Options::default();
    // 系统字体只加载一次并缓存（fontdb 用 Arc 共享；每次写画板都扫字体目录太慢）。
    opt.fontdb = cached_system_fonts();

    let tree = usvg::Tree::from_str(trimmed, &opt).map_err(|e| format!("svg 解析失败：{e}"))?;

    let size = tree.size();
    let (w, h) = (size.width(), size.height());
    if !(w.is_finite() && h.is_finite()) || w <= 0.0 || h <= 0.0 {
        return Err(format!("svg 尺寸非法：{w}x{h}"));
    }

    let (mut pw, mut ph) = (w.ceil() as u32, h.ceil() as u32);
    // 按比例缩到单边上限内。
    if pw > MAX_PIXELS_PER_SIDE || ph > MAX_PIXELS_PER_SIDE {
        let scale = (MAX_PIXELS_PER_SIDE as f32) / (pw.max(ph) as f32);
        pw = ((pw as f32) * scale).ceil().max(1.0) as u32;
        ph = ((ph as f32) * scale).ceil().max(1.0) as u32;
    }
    let pw = pw.max(1);
    let ph = ph.max(1);

    let mut pixmap = resvg::tiny_skia::Pixmap::new(pw, ph)
        .ok_or_else(|| format!("无法分配 {pw}x{ph} 画布"))?;

    let sx = pw as f32 / w;
    let sy = ph as f32 / h;
    let transform = resvg::tiny_skia::Transform::from_scale(sx, sy);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    pixmap
        .encode_png()
        .map_err(|e| format!("png 编码失败：{e}"))
}

/// 提交一次画板贴图渲染结果（2026-12-19 复审修复）。
///
/// 调用方先用 `spawn_blocking(render_svg_to_png)` 在锁外拿到 `rendered`，再在持
/// store 锁内调用本函数落库。规则：
/// - 渲染成功且 PNG 落盘成功 ⇒ 递增 revision、返回新 asset_id（第三项 Some 表示要下发 UpdateBoard）；
/// - 渲染失败（坏 SVG / 空 SVG）⇒ **不动 revision**，沿用旧贴图信息，也不下发 UpdateBoard；
/// - PNG 落盘失败 ⇒ 同样沿用旧贴图，不递增 revision（避免旧图配新版本号）。
///
/// 返回 `(revision, asset_id, should_push_update)`。
pub fn commit_rendered_board_texture(
    store: &mut crate::store::Store,
    scene_run_id: &str,
    rendered: Result<Vec<u8>, String>,
) -> (u64, Option<String>, Option<String>) {
    let prev = store.load_board_texture(scene_run_id).ok().flatten();
    let fallback = || match &prev {
        Some((a, r)) => (*r, Some(a.clone()), None),
        None => (0, None, None),
    };
    match rendered {
        Ok(png) => {
            // 先按「当前计数器 + 1」算出候选 revision，PNG 真正落盘成功后才递增计数器。
            let candidate = store.counter(scene_run_id, "board-revision").unwrap_or(0) + 1;
            match store_board_texture_bytes(store, scene_run_id, candidate, &png) {
                Ok(asset_id) => {
                    let revision = store.next_board_revision(scene_run_id).unwrap_or(candidate);
                    (revision, Some(asset_id.clone()), Some(asset_id))
                }
                Err(e) => {
                    tracing::warn!("画板贴图资源落盘失败（沿用旧贴图、不递增 revision）：{e}");
                    fallback()
                }
            }
        }
        Err(e) => {
            tracing::warn!("画板 SVG 渲染贴图失败（画板仍保存、旧贴图与 revision 保持不变）：{e}");
            fallback()
        }
    }
}

/// 把已渲染好的 PNG 字节落盘成 image 资源。
///
/// 与 [`render_svg_to_png`] 分开：渲染是纯 CPU（含首次系统字体扫描），应放在
/// `spawn_blocking` 里、持数据库锁之前完成；这里只做资源登记与写文件。
/// 返回 `Ok(asset_id)`，形如 `board-tex-{scene_run_id}-{revision}`。
pub fn store_board_texture_bytes(
    store: &crate::store::Store,
    scene_run_id: &str,
    revision: u64,
    png: &[u8],
) -> Result<String, String> {
    let asset_id = format!("board-tex-{}-{}", crate::store::safe_file_name(scene_run_id), revision);
    let meta = crate::protocol::AssetMeta {
        asset_id: asset_id.clone(),
        kind: crate::protocol::AssetKind::Image,
        bytes: png.len() as u64,
        scene_run_id: scene_run_id.to_string(),
        allowed_characters: vec![],
        created_at: crate::protocol::now_rfc3339(),
    };
    store
        .put_asset(&meta, png)
        .map_err(|e| format!("画板贴图资源落盘失败：{e}"))?;
    Ok(asset_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_simple_svg_to_png() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="44"><rect width="64" height="44" fill="#abc"/><circle cx="32" cy="22" r="10" fill="#123"/></svg>"##;
        let png = render_svg_to_png(svg).expect("应能渲染");
        assert!(png.len() > 8, "png 应有内容");
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'], "应是 PNG 魔数");
    }

    #[test]
    fn empty_or_broken_svg_errors_without_panic() {
        assert!(render_svg_to_png("").is_err());
        assert!(render_svg_to_png("   ").is_err());
        assert!(render_svg_to_png("<svg not-closed").is_err());
    }

    #[test]
    fn oversize_svg_is_clamped() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="4096" height="2048"><rect width="4096" height="2048" fill="#fff"/></svg>"##;
        let png = render_svg_to_png(svg).expect("应能渲染");
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n']);
    }
}
