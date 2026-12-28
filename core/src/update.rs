//! An update is fetched only after confirmation. Never execute an installer or use a
//! URL supplied by release notes. Keep the original alive until a normal application exit.
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

const CURRENT: &str = env!("CARGO_PKG_VERSION");
const LATEST: &str = "https://api.github.com/repos/yutat23/lightwrite/releases/latest";
const DOWNLOAD: &str = "https://github.com/yutat23/lightwrite/releases/download/";
const MAX_DOWNLOAD: u64 = 64 << 20;
#[cfg(not(windows))]
const PLATFORM: &str = "macos-arm64";
#[cfg(all(windows, target_arch = "aarch64"))]
const PLATFORM: &str = "windows-arm64";
#[cfg(all(windows, not(target_arch = "aarch64")))]
const PLATFORM: &str = "windows-x64";

fn version(s: &str) -> Option<[u32; 3]> {
    let mut n = [0; 3];
    let mut it = s.split('.');
    for part in &mut n {
        let raw = it.next()?;
        *part = raw.parse().ok()?;
        if part.to_string() != raw {
            return None;
        }
    }
    it.next().is_none().then_some(n)
}

#[derive(Debug)]
pub struct Update {
    version: String,
    name: String,
    digest: String,
    size: u64,
}

fn parse(bytes: &[u8]) -> Result<Option<Update>, String> {
    let info: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    if info["draft"] != false || info["prerelease"] != false {
        return Ok(None);
    }
    let tag = info["tag_name"]
        .as_str()
        .and_then(|s| s.strip_prefix('v'))
        .ok_or("リリースのタグを確認できません。")?;
    if version(tag).ok_or("未対応のバージョンです。")? <= version(CURRENT).unwrap() {
        return Ok(None);
    }
    let name = format!("LightWrite-{tag}-{PLATFORM}.zip");
    let asset = info["assets"]
        .as_array()
        .and_then(|a| a.iter().find(|a| a["name"] == name && a["state"] == "uploaded"))
        .ok_or("この環境用のパッケージがありません。")?;
    let size = asset["size"]
        .as_u64()
        .filter(|n| (1..=MAX_DOWNLOAD).contains(n))
        .ok_or("更新サイズが不正です。")?;
    let digest = asset["digest"]
        .as_str()
        .and_then(|s| s.strip_prefix("sha256:"))
        .filter(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("GitHubのSHA-256を取得できません。")?;
    Ok(Some(Update {
        version: tag.to_owned(),
        name,
        digest: digest.to_lowercase(),
        size,
    }))
}

pub(crate) fn system_curl() -> Result<Command, String> {
    #[cfg(not(windows))]
    let cmd = Command::new("/usr/bin/curl");
    #[cfg(windows)]
    let cmd = {
        use std::os::windows::process::CommandExt;
        let mut root = [0u16; 512];
        let n =
            unsafe { windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW(root.as_mut_ptr(), root.len() as u32) }
                as usize;
        if n == 0 || n >= root.len() {
            return Err("Windows のシステムディレクトリが見つかりません。".into());
        }
        let mut cmd = Command::new(PathBuf::from(String::from_utf16_lossy(&root[..n])).join("curl.exe"));
        cmd.creation_flags(0x08000000);
        cmd
    };
    Ok(cmd)
}

fn fetch(url: &str, max: u64) -> Result<Vec<u8>, String> {
    let output = system_curl()?
        .args([
            "--disable",
            "--silent",
            "--show-error",
            "--fail",
            "--location",
            "--max-redirs",
            "5",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "10",
            "--max-time",
            "120",
            "--max-filesize",
            &max.to_string(),
            "--user-agent",
            concat!("LightWrite/", env!("CARGO_PKG_VERSION")),
            url,
        ])
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() || output.stdout.len() as u64 > max {
        return Err(format!(
            "GitHub Releases から取得できませんでした。公開済みのリリースと接続を確認してください。\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(output.stdout)
}

pub struct Prepared {
    dir: tempfile::TempDir,
    current: PathBuf,
    new: PathBuf,
    installed_hash: [u8; 32],
    next_hash: [u8; 32],
    version: String,
}

impl Update {
    pub fn check() -> Result<Option<Self>, String> {
        parse(&fetch(LATEST, 2 << 20)?)
    }
    pub fn version(&self) -> &str {
        &self.version
    }
    pub fn prepare(&self) -> Result<Prepared, String> {
        let data = fetch(&format!("{DOWNLOAD}v{}/{}", self.version, self.name), self.size)?;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        self.stage(&data, &exe).map_err(|e| e.to_string())
    }

    fn stage(&self, data: &[u8], exe: &Path) -> io::Result<Prepared> {
        if data.len() as u64 != self.size || format!("{:x}", Sha256::digest(data)) != self.digest {
            return Err(io::Error::other("ダウンロードのSHA-256が一致しません。"));
        }
        #[cfg(windows)]
        let (current, binary, name) = (exe, Path::new("lightwrite.exe"), "lightwrite.exe");
        #[cfg(not(windows))]
        let (current, binary, name) = (
            exe.ancestors()
                .nth(3)
                .ok_or_else(|| io::Error::other("アプリの場所を確認できません。"))?,
            Path::new("LightWrite.app/Contents/MacOS/LightWrite"),
            "LightWrite.app",
        );
        if !exe.ends_with(binary) || current.is_symlink() {
            return Err(io::Error::other("配布版の LightWrite を使用してください。"));
        }
        let dir = tempfile::Builder::new()
            .prefix(".lightwrite-update-")
            .tempdir_in(current.parent().unwrap())?;
        let mut zip = zip::ZipArchive::new(Cursor::new(data))?;
        // Extract only known components, always to locally constructed paths.
        #[cfg(windows)]
        let files = ["lightwrite.exe"];
        #[cfg(not(windows))]
        let files = [
            "LightWrite.app/Contents/MacOS/LightWrite",
            "LightWrite.app/Contents/Info.plist",
            "LightWrite.app/Contents/PkgInfo",
            "LightWrite.app/Contents/Resources/themes.json",
            "LightWrite.app/Contents/Resources/AppIcon.icns",
            "LightWrite.app/Contents/Resources/LICENSE.txt",
            "LightWrite.app/Contents/Resources/THIRD-PARTY-NOTICES.txt",
            "LightWrite.app/Contents/_CodeSignature/CodeResources",
        ];
        let mut remaining = 128u64 << 20;
        for entry in files {
            let file = zip.by_name(entry)?;
            if !file.is_file() || file.is_symlink() || file.size() > remaining {
                return Err(io::Error::other("不正なZIPです。"));
            }
            let path = dir.path().join(entry);
            fs::create_dir_all(path.parent().unwrap())?;
            let mut dest = File::create_new(path)?;
            let size = file.size();
            if io::copy(&mut file.take(size + 1), &mut dest)? != size {
                return Err(io::Error::other("ZIPのサイズが一致しません。"));
            }
            dest.sync_all()?;
            remaining -= size;
        }
        let new = dir.path().join(name);
        let new_exe = dir.path().join(binary);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&new_exe, fs::Permissions::from_mode(0o755))?;
        }
        verify(&new, &self.version)?;
        let installed_hash = hash(exe)?;
        let next_hash = hash(&new_exe)?;
        Ok(Prepared {
            dir,
            current: current.to_path_buf(),
            new,
            installed_hash,
            next_hash,
            version: self.version.clone(),
        })
    }
}
fn hash(p: &Path) -> io::Result<[u8; 32]> {
    let mut digest = Sha256::new();
    io::copy(&mut File::open(p)?, &mut digest)?;
    Ok(digest.finalize().into())
}
#[cfg(target_os = "macos")]
fn verify(app: &Path, version: &str) -> io::Result<()> {
    // The macOS package is a thin 64-bit ARM executable. Check it without developer tools.
    let mut header = [0u8; 8];
    File::open(app.join("Contents/MacOS/LightWrite"))?.read_exact(&mut header)?;
    if header != [0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0, 0, 1] {
        return Err(io::Error::other("Apple Silicon 用のアプリではありません。"));
    }
    let property = |key: &str| -> io::Result<String> {
        let o = Command::new("/usr/bin/plutil")
            .args(["-extract", key, "raw"])
            .arg(app.join("Contents/Info.plist"))
            .output()?;
        if !o.status.success() {
            return Err(io::Error::other("アプリの情報を取得できません。"));
        }
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_owned())
    };
    if property("CFBundleIdentifier")? != "com.yutat23.LightWrite"
        || property("CFBundleShortVersionString")? != version
        || property("CFBundleExecutable")? != "LightWrite"
    {
        return Err(io::Error::other("アプリの識別子またはバージョンが一致しません。"));
    }
    let os = |s: &str| -> io::Result<[u32; 3]> {
        let mut numbers = [0; 3];
        for (i, part) in s.trim().split('.').enumerate() {
            if i >= 3 {
                return Err(io::Error::other("OS バージョンが不正です。"));
            }
            numbers[i] = part.parse().map_err(io::Error::other)?;
        }
        Ok(numbers)
    };
    let system = Command::new("/usr/bin/sw_vers").arg("-productVersion").output()?;
    if !system.status.success() || os(&String::from_utf8_lossy(&system.stdout))? < os(&property("LSMinimumSystemVersion")?)? {
        return Err(io::Error::other("このバージョンの macOS には対応していません。"));
    }
    if !Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict"])
        .arg(app)
        .status()?
        .success()
    {
        return Err(io::Error::other("アプリのコード署名を検証できません。"));
    }
    Ok(())
}
#[cfg(windows)]
fn verify(app: &Path, version: &str) -> io::Result<()> {
    let bytes = fs::read(app)?;
    let manifest = format!("name=\"LightWrite\" version=\"{version}.0\"");
    let pe = bytes
        .get(60..64)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
        .unwrap_or(0);
    let machine = if cfg!(target_arch = "aarch64") {
        b"PE\0\0\x64\xaa"
    } else {
        b"PE\0\0\x64\x86"
    };
    if !bytes.starts_with(b"MZ")
        || bytes.get(pe..pe + 6) != Some(machine)
        || memchr::memmem::find(&bytes, manifest.as_bytes()).is_none()
    {
        return Err(io::Error::other("実行ファイルの種類またはバージョンが一致しません。"));
    }
    Ok(())
}
#[cfg(not(any(windows, target_os = "macos")))]
fn verify(_: &Path, _: &str) -> io::Result<()> {
    Err(io::Error::other("unsupported OS"))
}

#[cfg(windows)]
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileW;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (from, to) = (wide(from), wide(to));
    // SAFETY: both buffers are live and NUL terminated. MoveFileW refuses an existing destination.
    if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

impl Prepared {
    /// Called after the normal quit sequence, so a cancelled quit never loses unsaved work.
    pub fn install(self) -> io::Result<()> {
        let exe = |p: &Path| {
            if cfg!(windows) {
                p.to_path_buf()
            } else {
                p.join("Contents/MacOS/LightWrite")
            }
        };
        if self.current.is_symlink()
            || self.new.is_symlink()
            || hash(&exe(&self.current))? != self.installed_hash
            || hash(&exe(&self.new))? != self.next_hash
        {
            return Err(io::Error::other("更新の準備後にアプリが変更されました。"));
        }
        verify(&self.new, &self.version)?;
        #[cfg(target_os = "macos")]
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;
            let from = CString::new(self.new.as_os_str().as_bytes())?;
            let to = CString::new(self.current.as_os_str().as_bytes())?;
            // SAFETY: both paths live through the call and are NUL terminated.
            if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        #[cfg(windows)]
        {
            // Only move into our own temporary directory. A previous copy that is still
            // mapped may remain there until Windows releases its image handle.
            let old = self.dir.path().join("previous.exe");
            move_new(&self.current, &old)?;
            if let Err(e) = move_new(&self.new, &self.current) {
                if let Err(restore) = move_new(&old, &self.current) {
                    let _ = self.dir.keep();
                    return Err(io::Error::other(format!(
                        "復旧できません。元のファイルは {} にあります。{restore}",
                        old.display()
                    )));
                }
                return Err(e);
            }
        }
        drop(self.dir);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Use a freshly built local archive, never the actual installation or GitHub.
    #[test]
    #[ignore = "requires the packaged app in build/"]
    fn package_update_in_isolation() {
        let name = format!("LightWrite-{CURRENT}-{PLATFORM}.zip");
        let archive = Path::new(env!("CARGO_MANIFEST_DIR")).join("../build").join(&name);
        let data = fs::read(&archive).unwrap();
        let u = Update {
            version: CURRENT.to_owned(),
            name,
            digest: format!("{:x}", Sha256::digest(&data)),
            size: data.len() as u64,
        };
        let dir = tempfile::tempdir().unwrap();
        let binary = if cfg!(windows) {
            "lightwrite.exe"
        } else {
            "LightWrite.app/Contents/MacOS/LightWrite"
        };
        let exe = dir.path().join(binary);
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"old").unwrap();
        let p = u.stage(&data, &exe).unwrap();
        fs::write(&exe, b"changed").unwrap();
        assert!(p.install().is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"changed");
        let p = u.stage(&data, &exe).unwrap();
        let new_hash = p.next_hash;
        p.install().unwrap();
        assert_eq!(hash(&exe).unwrap(), new_hash);
    }

    #[test]
    fn stable_release_requires_platform_and_digest() {
        let mut info = serde_json::json!({"draft":false,"prerelease":false,"tag_name":"v2.10.3","assets":[{
            "name":format!("LightWrite-2.10.3-{PLATFORM}.zip"),"size":4,"digest":format!("sha256:{}","a".repeat(64)),"state":"uploaded"
        }]});
        let get = |v: &serde_json::Value| parse(&serde_json::to_vec(v).unwrap());
        let u = get(&info).unwrap().unwrap();
        assert_eq!(u.version(), "2.10.3");
        assert!(u.stage(b"fake", Path::new("unused")).is_err());
        info["prerelease"] = true.into();
        assert!(get(&info).unwrap().is_none());
        info["prerelease"] = false.into();
        info["assets"][0]["digest"] = serde_json::Value::Null;
        assert!(get(&info).is_err());
        info["tag_name"] = "v0.0.1".into();
        assert!(get(&info).unwrap().is_none());
        assert!(version("0.3.0-beta").is_none());
        assert!(version("0.10.0") > version("0.9.0"));
    }
}
