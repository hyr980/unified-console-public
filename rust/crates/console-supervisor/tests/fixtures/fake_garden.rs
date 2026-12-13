// 测试用的**假 garden**：一个只会响应 `/healthz` 的最小 HTTP 服务。
//
// 为什么不用真 `console-garden.exe`：
//   `extensions/vr-garden/console-garden/` 可能还在另一个 agent 手里编译。
//   托管逻辑（找 exe → 注环境变量 → 等就绪 → 杀进程树 → 确认端口释放）
//   跟 garden 内部实现无关，用一个「行为已知」的最小替身反而验得更干净。
//
// 它刻意做到两点：
//   1. **端口只从 `GARDEN_PORT` 环境变量取**。绑上了就说明托管器真的把环境
//      变量注进去了；如果托管器漏注，它会退回 19390 —— 测试用随机端口，
//      于是必然 bind 失败 / 连不上，断言立刻红。
//   2. `/healthz` 返回 `{"ok":true,"service":"console-garden","pid":N}`，
//      pid 让测试能核对「健康页自报的进程」就是托管器记录的那个。
//
// 只用 std，没有依赖 —— `rustc` 单文件直接编。

use std::io::{Read, Write};
use std::net::TcpListener;

fn main() {
    let port: u16 = match std::env::var("GARDEN_PORT") {
        Ok(v) => match v.trim().parse() {
            Ok(p) => p,
            Err(_) => {
                eprintln!("GARDEN_PORT 不是数字：{v}");
                std::process::exit(2);
            }
        },
        Err(_) => {
            // 托管器必须注入 GARDEN_PORT。没注入就直接失败，别悄悄去绑默认端口
            // —— 那样测试会连到错误的端口上，反而出现「假绿」。
            eprintln!("缺少 GARDEN_PORT 环境变量");
            std::process::exit(3);
        }
    };

    // 顺带把托管器注入的目录取出来打印一遍：出问题时看 stderr 就能定位
    // 是哪个变量没注进去（stdout/stderr 在托管器里是 null，这里只作人工调试用）。
    for key in [
        "GARDEN_DATA_DIR",
        "GARDEN_WORKSPACE_DIR",
        "GARDEN_MODELS_DIR",
        "GARDEN_WORKERS_DIR",
        "CONSOLE_DATA_ROOT",
    ] {
        if std::env::var_os(key).is_none() {
            eprintln!("缺少 {key} 环境变量");
        }
    }
    let has_token = std::env::var_os("CONSOLE_INTERNAL_TOKEN").is_some();
    if !has_token {
        eprintln!("缺少 CONSOLE_INTERNAL_TOKEN 环境变量");
    }

    let listener = match TcpListener::bind(("127.0.0.1", port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("假 garden 绑定 127.0.0.1:{port} 失败：{e}");
            std::process::exit(4);
        }
    };

    for stream in listener.incoming() {
        let mut stream = match stream {
            Ok(s) => s,
            Err(_) => continue,
        };
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).unwrap_or(0);
        if n == 0 {
            continue;
        }
        let req = String::from_utf8_lossy(&buf[..n]);
        let path = req
            .split_whitespace()
            .nth(1)
            .unwrap_or("/")
            .split('?')
            .next()
            .unwrap_or("/")
            .to_string();

        let (code, body) = if path == "/healthz" {
            (
                "200 OK",
                format!(
                    "{{\"ok\":true,\"service\":\"console-garden\",\"pid\":{}}}",
                    std::process::id()
                ),
            )
        } else {
            ("404 Not Found", "{\"ok\":false}".to_string())
        };

        let resp = format!(
            "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.flush();
    }
}
