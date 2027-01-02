use rand::RngCore;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const HOST: &str = "127.0.0.1";

/// Local embedding selection. Defaults preserve the existing small quantized CPU model.
#[derive(Debug, Clone, serde::Deserialize, Default)]
#[serde(rename_all="camelCase", deny_unknown_fields)]
pub struct EmbeddingConfig {
    pub model_dir: Option<PathBuf>,
    pub model_file: Option<PathBuf>,
    pub runtime_dll: Option<PathBuf>,
    pub provider: Option<String>,
    pub device_id: Option<i32>,
    pub migration_stage: Option<PathBuf>,
}
pub const DEFAULT_EMBED_MODEL: &str = "bge-small-zh-v1.5";
impl EmbeddingConfig {
    pub fn load(root: &Path) -> Result<Self, String> {
        let config=std::env::var_os("MEM3_EMBED_CONFIG").map(PathBuf::from)
            .unwrap_or_else(||root.join("embedding-config.json"));
        let mut c=if config.exists() {
            serde_json::from_slice::<Self>(&fs::read(&config).map_err(|e|e.to_string())?)
                .map_err(|e|format!("invalid embedding config: {e}"))?
        } else if std::env::var_os("MEM3_EMBED_CONFIG").is_some() {
            return Err("explicit embedding config does not exist".into());
        } else {Self::default()};
        if let Some(v)=std::env::var_os("MEM3_MODEL").filter(|s|!s.is_empty()){c.model_dir=Some(v.into());}
        if let Some(v)=std::env::var_os("MEM3_MODEL_FILE").filter(|s|!s.is_empty()){c.model_file=Some(v.into());}
        if let Ok(v)=std::env::var("MEM3_EMBED_PROVIDER"){c.provider=Some(v);}
        if let Ok(v)=std::env::var("MEM3_DML_DEVICE"){c.device_id=Some(v.parse().map_err(|_|"invalid DirectML device index")?);}
        let provider=c.provider.as_deref().unwrap_or("cpu").to_ascii_lowercase();
        if provider!="cpu" && provider!="directml" {return Err("provider must be cpu or directml".into());}
        if c.device_id.is_some_and(|v|v<0){return Err("deviceId must be nonnegative".into());}
        c.provider=Some(provider);
        Ok(c)
    }
    pub fn directory(&self,root:&Path)->PathBuf {
        let p=self.model_dir.clone().unwrap_or_else(||PathBuf::from(DEFAULT_EMBED_MODEL));
        root.join(p)
    }
    pub fn files(&self,root:&Path)->Result<(PathBuf,PathBuf),String> {
        let dir=self.directory(root);
        let file=if let Some(p)=&self.model_file {dir.join(p)}
            else {
                let names=if dir.file_name().and_then(|s|s.to_str())==Some(DEFAULT_EMBED_MODEL) {
                    ["model_quantized.onnx","model_fp16.onnx","model.onnx"]
                } else {["model_fp16.onnx","model.onnx","model_quantized.onnx"]};
                names.iter().map(|n|dir.join("onnx").join(n)).find(|p|p.is_file())
                    .unwrap_or_else(||dir.join("onnx").join(names[0]))
            };
        let tok=dir.join("tokenizer.json");
        if !file.is_file(){return Err(format!("缺模型文件：{}",file.display()));}
        if !tok.is_file(){return Err(format!("缺分词器：{}",tok.display()));}
        Ok((file,tok))
    }
    pub fn is_legacy_default(&self,root:&Path)->bool {
        self.directory(root)==root.join(DEFAULT_EMBED_MODEL) &&
          self.files(root).ok().is_some_and(|(model,_)|model==root.join(DEFAULT_EMBED_MODEL).join("onnx/model_quantized.onnx"))
    }
}


#[derive(Debug, Clone, Copy)]
pub struct Ports {
    pub control: u16,
    pub office: u16,
    pub memory: u16,
    /// 媒体模块单一服务（P1 起取代旧 bili/douyin 两个后端）。默认 19394。
    pub media: u16,
    /// Git 板块（2026-12-09 新增）。默认 19398。
    pub git: u16,
}

impl Ports {
    pub fn from_env() -> Self {
        Self {
            control: env_u16("CONSOLE_PORT", 19395),
            office: env_u16("OFFICE_PORT", 8787),
            memory: env_u16("UC_MEMORY_V2_PORT", 19411),
            media: env_u16("MEDIA_PORT", 19394),
            git: env_u16("GIT_PORT", 19398),
        }
    }

    pub fn for_service(&self, service: &str) -> Option<u16> {
        match service {
            "control" => Some(self.control),
            "office" => Some(self.office),
            "memory" => Some(self.memory),
            "media" => Some(self.media),
            "git" => Some(self.git),
            _ => None,
        }
    }

    pub fn base_url(&self, service: &str) -> Option<String> {
        self.for_service(service)
            .map(|p| format!("http://{HOST}:{p}"))
    }
}

pub fn service_id(service: &str) -> Option<&'static str> {
    match service {
        "office" => Some("office-bridge"),
        "memory" => Some("memory-v2"),
        "media" => Some("media"),
        "git" => Some("git"),
        "control" => Some("console-supervisor"),
        _ => None,
    }
}

fn env_u16(key: &str, default: u16) -> u16 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(default)
}

/// Discover the repository checkout root if running inside a source checkout.
pub fn try_find_repo_root() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("CONSOLE_REPO_ROOT") {
        let p = PathBuf::from(explicit.trim());
        if !p.as_os_str().is_empty() && p.exists() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(root) = walk_up_for_root(&exe) {
            return Some(root);
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(root) = walk_up_for_root(&cwd) {
            return Some(root);
        }
    }
    None
}

/// Discover the repository root independent of process current working directory.
/// Follows docs/rust-local-layout.md: locate `local/` under project root, never fall back to legacy `data/`.
pub fn find_repo_root() -> PathBuf {
    if let Some(root) = try_find_repo_root() {
        return root;
    }
    // Compile-time fallback for cargo test / dev runs inside rust/crates/*
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(root) = walk_up_for_root(&manifest) {
        return root;
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

/// 程序目录下的 `local/`——源码仓库、便携包、安装包**同一个口径**。
///
/// ⚠️ 2026-12-12 用户定：**数据跟着程序目录走，别往 %LOCALAPPDATA% 塞**。
///
///    原来在「已安装的 release、又不在 repo checkout 里」时回落到
///    `%LOCALAPPDATA%\UnifiedConsole`。后果：装到 D 盘，数据却在 C 盘一个隐蔽位置；
///    想整体搬迁、备份、卸载都得分两处处理。
///    现在一律用**安装根**下的 `local`（数据 `local/data`、模型 `local/models`）。
///
/// ⚠️ 关键：安装包里**后端 exe 在 `<安装目录>\bin\`**，所以「exe 同级」是 `bin`，
///    不是安装根。直接用 exe 同级会得到 `<安装目录>\bin\local\data`（2026-12-12 实撞）。
///    判据：exe 所在目录名叫 `bin`（且上一级不像源码仓库）⇒ 安装根 = 上一级。
///
///    首次启动时 `local/` 还不存在，本函数不判存在性，调用方 create_dir_all。
pub fn default_app_data_root() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    // 安装包布局：<安装根>\bin\console-*.exe
    if exe_dir
        .file_name()
        .map(|n| n.eq_ignore_ascii_case("bin"))
        .unwrap_or(false)
    {
        if let Some(parent) = exe_dir.parent() {
            // 上一级要是源码仓库的 rust\target\release，就别往上提 —— 那种情况
            // 走的是 checkout 分支，根目录由 find_repo_root 给，不该落到这儿。
            if !parent.join("rust").join("Cargo.toml").exists() {
                return parent.join("local");
            }
        }
    }
    exe_dir.join("local")
}

/// Resolve a sibling UC binary (`console-supervisor`, `console-office`, etc.) across:
///   1. `UC_BIN_DIR` / `CONSOLE_BIN_DIR`
///   2. Same directory as current executable (release bundle / installed layout)
///   3. Source checkout `rust/target/release` -> `rust/target/debug`
pub fn resolve_binary(bin_base_name: &str) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) && !bin_base_name.ends_with(".exe") {
        format!("{bin_base_name}.exe")
    } else {
        bin_base_name.to_string()
    };

    for var in ["UC_BIN_DIR", "CONSOLE_BIN_DIR"] {
        if let Ok(dir) = std::env::var(var) {
            let trimmed = dir.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed).join(&exe_name);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }

    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            let p = dir.join(&exe_name);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    if let Some(repo) = try_find_repo_root() {
        for profile in ["release", "debug"] {
            let p = repo.join("rust").join("target").join(profile).join(&exe_name);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    None
}

fn walk_up_for_root(start: &Path) -> Option<PathBuf> {
    let mut cur = if start.is_file() {
        start.parent()?.to_path_buf()
    } else {
        start.to_path_buf()
    };
    for _ in 0..10 {
        if cur.join("docs").join("rust-local-layout.md").exists()
            || (cur.join("package.json").exists() && cur.join("rust").join("Cargo.toml").exists())
        {
            return Some(cur);
        }
        if !cur.pop() {
            break;
        }
    }
    None
}

/// Unified local directory layout per docs/rust-local-layout.md:
///   <repo_root>/local/data/   (or CONSOLE_DATA_ROOT for isolated tests)
///   <repo_root>/local/models/ (or CONSOLE_MODELS_ROOT / MEM3_MODELS_ROOT)
/// Never falls back to legacy Node.js `data/` or `运行/数据/`.
#[derive(Debug, Clone)]
pub struct LocalLayout {
    pub repo_root: PathBuf,
    pub data_root: PathBuf,
    pub models_root: PathBuf,
}

/// 这个目录像不像「UC 的发行根」（安装包 / 便携包）。
///
/// ⚠️ 2026-12-12 审查（M1）：桌面端 `desktop/src-tauri/src/lib.rs` 与后端这里
///    原来各判一套，判据不一致 ⇒ 便携包场景桌面端指向包内 `local/`、后端却
///    落回仓库 `local/`，被 `check_supervisor_root` 拒连。
///
///    现在三处特征都认，两边用同一套：
///      · `.uc-portable` 标记（便携包，`scripts/bundle/portable-package.ps1` 会建）
///      · `bin/console-supervisor[.exe]`（安装包与便携包都有后端）
///      · `host/` 或 `tools/`（安装包特有；便携包没有，所以不能只认这个）
///
///    注意：**不能用「local/data 是否已存在」来判断** —— 首次启动时它还没建出来。
pub fn looks_like_install_root(root: &Path) -> bool {
    if root.join(".uc-portable").exists() {
        return true;
    }
    let exe = if cfg!(windows) {
        "console-supervisor.exe"
    } else {
        "console-supervisor"
    };
    root.join("bin").join(exe).exists()
        || root.join("host").exists()
        || root.join("tools").join("install-host-plugin.mjs").exists()
}

impl LocalLayout {
    pub fn from_env() -> Self {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));

        // ⚠️ 2026-12-12 顺序很关键：**先判断是不是安装形态，再看源码仓库**。
        //
        //    `try_find_repo_root()` 会看 `current_dir()`。安装版若从仓库目录被拉起，
        //    （双击的快捷方式工作目录、或宿主进程继承了 cwd）就会被误判成 dev checkout，
        //    数据根跟着跑到仓库 `local/` 去 —— 实测就是 `D:\unified-console-public\local\data`。
        //
        //    ⚠️ 2026-12-12 审查（M1）：这里的判据必须与桌面端
        //    `desktop/src-tauri/src/lib.rs::find_workspace_root` **保持一致**，
        //    否则会出现「桌面端指向便携包 local、后端指向仓库 local」，
        //    进而被 `check_supervisor_root` 拒连。
        //    三处形态都要认：`.uc-portable` 标记、`bin/console-supervisor(.exe)`、`host/` 或 `tools/`。
        let install_local = exe_dir.as_ref().and_then(|d| {
            let is_bin = d
                .file_name()
                .map(|n| n.eq_ignore_ascii_case("bin"))
                .unwrap_or(false);
            let root = if is_bin { d.parent()?.to_path_buf() } else { d.clone() };
            // 源码仓库的 rust/target/release 不认（那是开发构建）
            if root.join("rust").join("Cargo.toml").exists() {
                return None;
            }
            looks_like_install_root(&root).then(|| root.join("local"))
        });

        let checkout_root = if install_local.is_some() {
            None
        } else {
            try_find_repo_root()
        };

        let default_base = if let Some(local) = install_local {
            local
        } else if let Some(ref repo) = checkout_root {
            repo.join("local")
        } else {
            default_app_data_root()
        };

        let repo_root = checkout_root
            .or(exe_dir)
            .unwrap_or_else(find_repo_root);

        let data_root = std::env::var("CONSOLE_DATA_ROOT")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| default_base.join("data"));
        let models_root = std::env::var("CONSOLE_MODELS_ROOT")
            .or_else(|_| std::env::var("MEM3_MODELS_ROOT"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| default_base.join("models"));
        Self {
            repo_root,
            data_root,
            models_root,
        }
    }

    pub fn from_roots(repo_root: PathBuf, data_root: PathBuf, models_root: PathBuf) -> Self {
        Self {
            repo_root,
            data_root,
            models_root,
        }
    }

    /// Create `local/data` and `local/models` on first run per docs/rust-local-layout.md.
    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        fs::create_dir_all(&self.data_root)?;
        fs::create_dir_all(&self.models_root)?;
        Ok(())
    }

    pub fn control_dir(&self) -> PathBuf {
        self.data_root.join("control")
    }

    pub fn office_dir(&self) -> PathBuf {
        std::env::var("OFFICE_DATA_DIR")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.data_root.join("office"))
    }

    pub fn memory_dir(&self) -> PathBuf {
        std::env::var("MEM3_DATA_DIR")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.data_root.join("memory"))
    }

    /// 媒体模块单一服务的配置目录（`<data_root>/media`，§9：media/{gemini,bili,douyin}/webview、media/cache）。
    pub fn media_dir(&self) -> PathBuf {
        std::env::var("MEDIA_DATA_DIR")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.data_root.join("media"))
    }

    pub fn internal_token_file(&self) -> PathBuf {
        self.control_dir().join("internal.token")
    }

    pub fn memory_model_dir(&self) -> PathBuf {
        EmbeddingConfig::load(&self.models_root).unwrap_or_default().directory(&self.models_root)
    }
}

pub fn read_internal_token(data_root: &Path) -> String {
    let path = data_root.join("control").join("internal.token");
    fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

#[cfg(windows)]
fn restrict_new_token_file(path: &Path) -> std::io::Result<()> {
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, ptr};
    #[repr(C)]
    struct SidAndAttributes { sid: *mut c_void, attributes: u32 }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn CloseHandle(handle: isize) -> i32;
        fn LocalFree(handle: *mut c_void) -> *mut c_void;
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(process: isize, access: u32, token: *mut isize) -> i32;
        fn GetTokenInformation(token: isize, class: u32, info: *mut c_void, len: u32, used: *mut u32) -> i32;
        fn ConvertSidToStringSidW(sid: *mut c_void, result: *mut *mut u16) -> i32;
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl: *const u16, rev: u32, sd: *mut *mut c_void, size: *mut u32) -> i32;
        fn GetSecurityDescriptorDacl(sd: *mut c_void, present: *mut i32, dacl: *mut *mut c_void, defaulted: *mut i32) -> i32;
        fn SetNamedSecurityInfoW(name: *mut u16, kind: u32, info: u32, owner: *mut c_void, group: *mut c_void, dacl: *mut c_void, sacl: *mut c_void) -> u32;
    }
    unsafe {
        let mut token = 0isize;
        if OpenProcessToken(GetCurrentProcess(), 0x0008, &mut token) == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, 1, ptr::null_mut(), 0, &mut needed);
        if needed < std::mem::size_of::<SidAndAttributes>() as u32 {
            let err = std::io::Error::last_os_error();
            let _ = CloseHandle(token);
            return Err(err);
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(token, 1, buf.as_mut_ptr().cast(), needed, &mut needed);
        let err = std::io::Error::last_os_error();
        let _ = CloseHandle(token);
        if ok == 0 || needed < std::mem::size_of::<SidAndAttributes>() as u32 {
            return Err(err);
        }
        let sid = ptr::read_unaligned(buf.as_ptr() as *const SidAndAttributes).sid;
        if sid.is_null() { return Err(std::io::Error::other("missing token owner SID")); }
        let mut sid_text: *mut u16 = ptr::null_mut();
        if ConvertSidToStringSidW(sid, &mut sid_text) == 0 || sid_text.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let mut len = 0usize;
        while *sid_text.add(len) != 0 { len += 1; }
        let sid_string = String::from_utf16_lossy(std::slice::from_raw_parts(sid_text, len));
        let _ = LocalFree(sid_text.cast());
        let sddl: Vec<u16> = format!("D:P(A;;FA;;;{sid_string})(A;;FA;;;SY)").encode_utf16().chain(std::iter::once(0)).collect();
        let mut sd: *mut c_void = ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), 1, &mut sd, ptr::null_mut()) == 0 || sd.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let mut present = 0i32;
        let mut defaulted = 0i32;
        let mut dacl = ptr::null_mut();
        let result = if GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) == 0 || present == 0 || dacl.is_null() {
            Err(std::io::Error::other("token owner DACL unavailable"))
        } else {
            let mut name: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
            let rc = SetNamedSecurityInfoW(name.as_mut_ptr(), 1, 0x8000_0004, ptr::null_mut(), ptr::null_mut(), dacl, ptr::null_mut());
            if rc == 0 { Ok(()) } else { Err(std::io::Error::from_raw_os_error(rc as i32)) }
        };
        let _ = LocalFree(sd);
        result
    }
}

/// Reuse existing internal token if present; otherwise atomically create a new 32-byte hex token
/// using O_EXCL (`create_new(true)`). Never deleted on exit (matches shared/env.mjs contract).
pub fn mint_internal_token(data_root: &Path) -> String {
    mint_private_token_file(&data_root.join("control").join("internal.token"))
}

/// A distinct local desktop credential; never reuse the host/internal credential.
pub fn mint_memory_v2_desktop_token(data_root: &Path) -> String {
    mint_private_token_file(&data_root.join("control").join("memory-v2-desktop.token"))
}

fn mint_private_token_file(file_path: &Path) -> String {
    let read_existing = || fs::read_to_string(file_path).map(|s| s.trim().to_string()).unwrap_or_default();
    let existing = read_existing();
    if !existing.is_empty() {
        return existing;
    }
    let Some(dir) = file_path.parent() else { return String::new(); };
    if let Err(e) = fs::create_dir_all(&dir) {
        eprintln!("[env] 无法创建控制面目录 {}: {}", dir.display(), e);
        return String::new();
    }
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    let token = hex::encode(bytes);

    let tmp_name = format!(".{}.{}.{}.tmp", file_path.file_name().and_then(|s| s.to_str()).unwrap_or("token"), std::process::id(), chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0));
    let tmp_path = dir.join(tmp_name);
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    match opts.open(&tmp_path) {
        Ok(mut f) => {
            // The temporary file is empty until its owner-only ACL is established.
            #[cfg(windows)]
            if let Err(e) = restrict_new_token_file(&tmp_path) {
                drop(f);
                let _ = fs::remove_file(&tmp_path);
                eprintln!("[env] 无法保护新内部凭条，未发布: {e}");
                return String::new();
            }
            if let Err(e) = writeln!(f, "{token}") {
                drop(f);
                let _ = fs::remove_file(&tmp_path);
                eprintln!("[env] 内部凭条写不进 {}: {}", tmp_path.display(), e);
                return String::new();
            }
            if let Err(e) = f.sync_all() { drop(f); let _ = fs::remove_file(&tmp_path); eprintln!("[env] 内部凭条同步失败 {}: {}", tmp_path.display(), e); return String::new(); }
            drop(f);
            let published = match fs::hard_link(&tmp_path, &file_path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => { let _ = fs::remove_file(&tmp_path); return read_existing(); }
                Err(e) => Err(e),
            };
            let _ = fs::remove_file(&tmp_path);
            match published { Ok(()) => token, Err(e) => { eprintln!("[env] 内部凭条发布失败 {}: {}", file_path.display(), e); read_existing() } }

        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => read_existing(),
        Err(e) => {
            eprintln!("[env] 内部凭条写不进 {}: {}", file_path.display(), e);
            String::new()
        }
    }
}

/// Constant-time string comparison to avoid timing leaks on internal tokens.
/// Avoids early return on length mismatch by scanning the longer length.
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut diff: usize = ab.len() ^ bb.len();
    let max_len = ab.len().max(bb.len());
    for i in 0..max_len {
        let x = ab.get(i).copied().unwrap_or(0);
        let y = bb.get(i).copied().unwrap_or(0);
        diff |= (x ^ y) as usize;
    }
    diff == 0
}

pub fn normalize_path_for_compare(p: &str) -> String {
    let mut s = p.trim().replace('\\', "/");
    while s.ends_with('/') && s.len() > 1 {
        s.pop();
    }
    #[cfg(windows)]
    {
        s = s.to_lowercase();
    }
    s
}

/// 规范化工作区绝对路径键（供 `console-mcp` 与 `console-memory` 共用）：
/// - 统一使用 `/`，折叠 `.`、`..` 与连续斜杠；
/// - 仅对 Windows 盘符 / UNC 路径转小写，POSIX 路径保留原大小写；
/// - Windows 根盘符保留尾斜杠（`d:/`），非根子路径不带尾斜杠（`d:/foo/bar`）。
pub fn canonical_workspace_key(raw: &str) -> String {
    let joined = raw.trim().replace('\\', "/");
    let is_unc = joined.starts_with("//");
    let is_win = joined.as_bytes().get(1) == Some(&b':') || is_unc;
    let prefix_len = if is_win && !is_unc { 2 } else { 0 };
    let (prefix, rest) = joined.split_at(prefix_len.min(joined.len()));
    let mut segs: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if !segs.is_empty() {
                    segs.pop();
                }
            }
            s => segs.push(s),
        }
    }
    let rebuilt = if is_unc {
        format!("//{}", segs.join("/"))
    } else if is_win {
        format!("{}/{}", prefix, segs.join("/"))
    } else if joined.starts_with('/') {
        format!("/{}", segs.join("/"))
    } else {
        segs.join("/")
    };
    if is_win {
        rebuilt.to_lowercase()
    } else {
        rebuilt
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn canonical_workspace_key_normalizes_separators_dots_and_case() {
        assert_eq!(canonical_workspace_key(r"D:\Unity\a\..\b\\"), "d:/unity/b");
        assert_eq!(canonical_workspace_key("d:/unity//b/"), "d:/unity/b");
        assert_eq!(canonical_workspace_key(r"D:\"), "d:/");
        assert_eq!(canonical_workspace_key(r"\\Server\Share\dir\.\sub\"), "//server/share/dir/sub");
        assert_eq!(canonical_workspace_key("/Home/User/Proj/../App/"), "/Home/User/App");
    }

    #[test]
    fn layout_creates_local_dirs_and_mints_idempotent_token() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("local").join("data");
        let models = tmp.path().join("local").join("models");
        let layout = LocalLayout::from_roots(tmp.path().to_path_buf(), data.clone(), models.clone());
        layout.ensure_dirs().unwrap();
        assert!(data.is_dir());
        assert!(models.is_dir());

        let t1 = mint_internal_token(&data);
        assert_eq!(t1.len(), 64);
        let t2 = mint_internal_token(&data);
        assert_eq!(t1, t2, "must reuse existing internal.token");
        assert!(constant_time_eq(&t1, &t2));
        assert!(!constant_time_eq(&t1, "wrong"));
    }
}
