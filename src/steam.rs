//! Steam library discovery: locate the Steam root, enumerate libraries from
//! libraryfolders.vdf, read appmanifest_*.acf, and detect Steam Cloud usage.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::vdf;

#[derive(Debug)]
pub struct InstalledGame {
    pub app_id: u64,
    pub name: String,
    pub install_dir: String,
    pub library: PathBuf,
}

pub fn find_steam_root() -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    let candidates: Vec<PathBuf> = if cfg!(target_os = "macos") {
        vec![home.join("Library/Application Support/Steam")]
    } else if cfg!(target_os = "windows") {
        let mut v = Vec::new();
        // Where Steam itself says it lives (covers installs on other drives).
        if let Some(path) = windows_steam_path() {
            v.push(path);
        }
        if let Ok(pf) = std::env::var("ProgramFiles(x86)") {
            v.push(PathBuf::from(pf).join("Steam"));
        }
        v.push(PathBuf::from(r"C:\Program Files (x86)\Steam"));
        v
    } else {
        vec![
            home.join(".local/share/Steam"),
            home.join(".steam/steam"),
            // Flatpak Steam on SteamOS-like setups
            home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
        ]
    };
    candidates
        .into_iter()
        .find(|p| p.join("steamapps").is_dir())
}

#[cfg(windows)]
fn windows_steam_path() -> Option<PathBuf> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    let key = RegKey::predef(HKEY_CURRENT_USER).open_subkey("Software\\Valve\\Steam").ok()?;
    let path: String = key.get_value("SteamPath").ok()?;
    Some(PathBuf::from(path))
}

#[cfg(not(windows))]
fn windows_steam_path() -> Option<PathBuf> {
    None
}

/// All Steam library directories (each containing a `steamapps` folder).
/// A path spelling-independent key: on Windows the registry says
/// `c:/program files (x86)/steam` while libraryfolders.vdf says
/// `C:\\Program Files (x86)\\Steam` for the same folder.
fn normalize_windows_path(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

fn library_key(path: &Path) -> String {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = resolved.to_string_lossy();
    if cfg!(windows) {
        // canonicalize adds a `\\?\` prefix on Windows.
        normalize_windows_path(text.trim_start_matches(r"\\?\"))
    } else {
        text.into_owned()
    }
}

pub fn libraries(root: &Path) -> Result<Vec<PathBuf>> {
    let mut libs = vec![root.to_path_buf()];
    let mut seen = vec![library_key(root)];
    let lf = root.join("steamapps/libraryfolders.vdf");
    if let Ok(text) = fs::read_to_string(&lf) {
        let doc = vdf::parse(&text).context("parsing libraryfolders.vdf")?;
        if let Some(folders) = vdf::get_obj(&doc, "libraryfolders") {
            for value in folders.values() {
                if let Some(entry) = value.as_obj()
                    && let Some(path) = vdf::get_str(entry, "path") {
                        let path = PathBuf::from(path);
                        let key = library_key(&path);
                        if path.join("steamapps").is_dir() && !seen.contains(&key) {
                            seen.push(key);
                            libs.push(path);
                        }
                    }
            }
        }
    }
    Ok(libs)
}

/// Steam appids for shared prerequisite/runtime installs that show up as
/// ordinary `appmanifest_*.acf` entries alongside real games but aren't
/// games themselves, so they'd otherwise appear as permanently
/// "not in manifest" rows. Steam gives no reliable type flag in the ACF
/// itself (that lives in the binary appinfo.vdf), so this is a denylist of
/// known IDs. Compatibility tools (Proton, Steam Linux Runtime) don't need
/// listing: `installed_games` recognizes them by their toolmanifest.vdf.
const NON_GAME_APP_IDS: &[u64] = &[
    228980, // Steamworks Common Redistributables
];

pub fn installed_games(libraries: &[PathBuf]) -> Result<Vec<InstalledGame>> {
    let mut games = Vec::new();
    for library in libraries {
        let steamapps = library.join("steamapps");
        let entries = match fs::read_dir(&steamapps) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let file_name = entry.file_name().to_string_lossy().into_owned();
            if !file_name.starts_with("appmanifest_") || !file_name.ends_with(".acf") {
                continue;
            }
            let text = match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(_) => continue,
            };
            let doc = match vdf::parse(&text) {
                Ok(doc) => doc,
                Err(err) => {
                    eprintln!("warning: failed to parse {}: {err}", path.display());
                    continue;
                }
            };
            let Some(state) = vdf::get_obj(&doc, "appstate") else {
                continue;
            };
            let Some(app_id) = vdf::get_str(state, "appid").and_then(|s| s.parse().ok()) else {
                continue;
            };
            if NON_GAME_APP_IDS.contains(&app_id) || games.iter().any(|g: &InstalledGame| g.app_id == app_id) {
                continue;
            }
            let install_dir = vdf::get_str(state, "installdir").unwrap_or_default().to_owned();
            // Compatibility tools (Proton, Steam Linux Runtime, ...) all ship
            // a toolmanifest.vdf in their install dir; games never do.
            if !install_dir.is_empty() && steamapps.join("common").join(&install_dir).join("toolmanifest.vdf").is_file() {
                continue;
            }
            games.push(InstalledGame {
                app_id,
                name: vdf::get_str(state, "name").unwrap_or("?").to_owned(),
                install_dir,
                library: library.clone(),
            });
        }
    }
    games.sort_by_key(|g| g.name.to_lowercase());
    Ok(games)
}

/// Heuristic: Steam Cloud is active for an app if any account's userdata has a
/// remotecache.vdf (or remote dir) for it. Complements the manifest's
/// `cloud.steam` flag; appinfo.vdf (`ufs` section) parsing is a Phase 1 TODO.
pub fn steam_cloud_active(root: &Path, app_id: u64) -> bool {
    let userdata = root.join("userdata");
    let Ok(accounts) = fs::read_dir(&userdata) else {
        return false;
    };
    for account in accounts.flatten() {
        let app_dir = account.path().join(app_id.to_string());
        if app_dir.join("remotecache.vdf").is_file() || app_dir.join("remote").is_dir() {
            return true;
        }
    }
    false
}

/// SteamID64 = this base + the 32-bit account ID used in `userdata/`.
const STEAMID64_BASE: u64 = 76_561_197_960_265_728;

/// The account signed in to Steam here — the cloud namespace (D4). From
/// `config/loginusers.vdf`: the user marked `MostRecent`, else the newest
/// `timestamp`. Falls back to the lowest `userdata` ID when that file is
/// missing or names an account with no `userdata` folder.
pub fn current_account(root: &Path) -> Option<String> {
    let known = account_ids(root);
    let recent = fs::read_to_string(root.join("config/loginusers.vdf"))
        .ok()
        .and_then(|text| most_recent_login(&text))
        .filter(|id| known.contains(id));
    recent.or_else(|| known.into_iter().next())
}

fn most_recent_login(text: &str) -> Option<String> {
    let doc = vdf::parse(text).ok()?;
    let users = vdf::get_obj(&doc, "users")?;
    let rank = |entry: &vdf::Obj| {
        let most_recent = vdf::get_str(entry, "mostrecent") == Some("1");
        let timestamp: u64 = vdf::get_str(entry, "timestamp").and_then(|t| t.parse().ok()).unwrap_or(0);
        (most_recent, timestamp)
    };
    let (id64, _) = users
        .iter()
        .filter_map(|(id, value)| Some((id.parse::<u64>().ok()?, rank(value.as_obj()?))))
        .max_by_key(|(_, rank)| *rank)?;
    id64.checked_sub(STEAMID64_BASE).map(|id| id.to_string())
}

/// Steam account IDs (accountid3) present on this machine — the basis for the
/// per-account cloud namespace (D4).
pub fn account_ids(root: &Path) -> Vec<String> {
    let mut ids = Vec::new();
    if let Ok(entries) = fs::read_dir(root.join("userdata")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.chars().all(|c| c.is_ascii_digit()) && name != "0" {
                ids.push(name);
            }
        }
    }
    ids.sort();
    ids
}

/// App IDs that have Steam Cloud enabled according to `appinfo.vdf`.
///
/// Parses the binary v29 `appcache/appinfo.vdf` file to find apps whose
/// `ufs` (User File Storage) section has a non-zero `quota` or
/// `maxnumfiles`, which means Steam Cloud is configured for that app.
/// Returns an empty set on any parse failure — callers fall back to the
/// manifest flag and the userdata heuristic.
pub fn appinfo_cloud_apps(root: &Path) -> HashSet<u64> {
    match appinfo_cloud_apps_inner(root) {
        Ok(set) => set,
        Err(err) => {
            eprintln!("warning: appinfo.vdf parse: {err}");
            HashSet::new()
        }
    }
}

fn appinfo_cloud_apps_inner(root: &Path) -> Result<HashSet<u64>> {
    let data = fs::read(root.join("appcache/appinfo.vdf"))
        .context("reading appinfo.vdf")?;
    ensure_len(&data, 16)?;

    let magic = u32_le(&data, 0);
    if magic >> 8 != 0x07_5644 {
        anyhow::bail!("unsupported appinfo.vdf magic 0x{magic:08x}");
    }

    let st_offset = u64_le(&data, 8) as usize;
    ensure_len(&data, st_offset + 4)?;
    let st_count = u32_le(&data, st_offset) as usize;

    let strings = read_string_table(&data, st_offset + 4, st_count)?;

    let idx_ufs = find_str_index(&strings, "ufs");
    let idx_quota = find_str_index(&strings, "quota");
    let idx_maxnumfiles = find_str_index(&strings, "maxnumfiles");

    if idx_ufs.is_none() {
        return Ok(HashSet::new());
    }
    let idx_ufs = idx_ufs.unwrap() as u32;

    let mut cloud_apps = HashSet::new();
    let mut pos = 16;

    while pos + 8 <= st_offset {
        let app_id = u32_le(&data, pos) as u64;
        if app_id == 0 {
            break;
        }
        pos += 4;
        let size = u32_le(&data, pos) as usize;
        pos += 4;
        let entry_end = pos + size;

        let vdf_start = pos + 64;
        if vdf_start < entry_end {
            if scan_ufs_cloud(&data[vdf_start..entry_end], idx_ufs, idx_quota, idx_maxnumfiles) {
                cloud_apps.insert(app_id);
            }
        }
        pos = entry_end;
    }
    Ok(cloud_apps)
}

const BV_SUBTREE: u8 = 0x00;
const BV_STRING: u8 = 0x01;
const BV_INT32: u8 = 0x02;
const BV_FLOAT: u8 = 0x03;
const BV_COLOR: u8 = 0x06;
const BV_UINT64: u8 = 0x07;
const BV_END: u8 = 0x08;

fn scan_ufs_cloud(
    data: &[u8],
    idx_ufs: u32,
    idx_quota: Option<usize>,
    idx_maxnumfiles: Option<usize>,
) -> bool {
    let mut pos = 0;
    scan_ufs_recursive(data, &mut pos, idx_ufs, idx_quota, idx_maxnumfiles, 0)
}

fn scan_ufs_recursive(
    data: &[u8],
    pos: &mut usize,
    idx_ufs: u32,
    idx_quota: Option<usize>,
    idx_maxnumfiles: Option<usize>,
    depth: u8,
) -> bool {
    if depth > 15 {
        return false;
    }
    while *pos + 5 <= data.len() {
        let tb = data[*pos];
        *pos += 1;
        if tb == BV_END {
            return false;
        }
        if *pos + 4 > data.len() {
            return false;
        }
        let key_idx = u32_le(data, *pos);
        *pos += 4;

        match tb {
            BV_SUBTREE => {
                if key_idx == idx_ufs {
                    return check_ufs_contents(data, pos, idx_quota, idx_maxnumfiles);
                }
                if scan_ufs_recursive(data, pos, idx_ufs, idx_quota, idx_maxnumfiles, depth + 1) {
                    return true;
                }
            }
            BV_STRING => {
                skip_cstring(data, pos);
            }
            BV_INT32 | BV_FLOAT | BV_COLOR => {
                *pos += 4;
            }
            BV_UINT64 => {
                *pos += 8;
            }
            _ => return false,
        }
    }
    false
}

fn check_ufs_contents(
    data: &[u8],
    pos: &mut usize,
    idx_quota: Option<usize>,
    idx_maxnumfiles: Option<usize>,
) -> bool {
    let mut found = false;
    while *pos + 5 <= data.len() {
        let tb = data[*pos];
        *pos += 1;
        if tb == BV_END {
            return found;
        }
        if *pos + 4 > data.len() {
            return found;
        }
        let key_idx = u32_le(data, *pos) as usize;
        *pos += 4;

        match tb {
            BV_SUBTREE => {
                skip_subtree(data, pos);
            }
            BV_INT32 | BV_FLOAT | BV_COLOR => {
                if *pos + 4 <= data.len() {
                    let val = u32_le(data, *pos);
                    if val > 0 && (Some(key_idx) == idx_quota || Some(key_idx) == idx_maxnumfiles) {
                        found = true;
                    }
                }
                *pos += 4;
            }
            BV_UINT64 => {
                *pos += 8;
            }
            BV_STRING => {
                skip_cstring(data, pos);
            }
            _ => return found,
        }
    }
    found
}

fn skip_subtree(data: &[u8], pos: &mut usize) {
    let mut depth: u32 = 1;
    while *pos < data.len() && depth > 0 {
        let tb = data[*pos];
        *pos += 1;
        if tb == BV_END {
            depth -= 1;
            continue;
        }
        *pos += 4;
        match tb {
            BV_SUBTREE => depth += 1,
            BV_STRING => skip_cstring(data, pos),
            BV_INT32 | BV_FLOAT | BV_COLOR => *pos += 4,
            BV_UINT64 => *pos += 8,
            _ => return,
        }
    }
}

fn skip_cstring(data: &[u8], pos: &mut usize) {
    while *pos < data.len() {
        let b = data[*pos];
        *pos += 1;
        if b == 0 {
            return;
        }
    }
}

fn u32_le(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([data[offset], data[offset + 1], data[offset + 2], data[offset + 3]])
}

fn u64_le(data: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        data[offset], data[offset + 1], data[offset + 2], data[offset + 3],
        data[offset + 4], data[offset + 5], data[offset + 6], data[offset + 7],
    ])
}

fn ensure_len(data: &[u8], n: usize) -> Result<()> {
    anyhow::ensure!(data.len() >= n, "appinfo.vdf too short ({} < {n})", data.len());
    Ok(())
}

fn read_string_table(data: &[u8], start: usize, count: usize) -> Result<Vec<String>> {
    let mut strings = Vec::with_capacity(count.min(65536));
    let mut pos = start;
    for _ in 0..count {
        let end = memchr_zero(data, pos).context("unterminated string in table")?;
        strings.push(String::from_utf8_lossy(&data[pos..end]).into_owned());
        pos = end + 1;
    }
    Ok(strings)
}

fn memchr_zero(data: &[u8], start: usize) -> Option<usize> {
    data[start..].iter().position(|&b| b == 0).map(|i| start + i)
}

fn find_str_index(strings: &[String], needle: &str) -> Option<usize> {
    strings.iter().position(|s| s == needle)
}

#[derive(Debug)]
pub struct SteamUser {
    pub account_id: String,
    pub steam_id64: String,
    pub persona_name: String,
    pub avatar_path: Option<PathBuf>,
}

/// Discover all Steam users on this machine by cross-referencing the
/// `userdata/` account directories with `config/loginusers.vdf` (which
/// carries persona names) and `config/avatarcache/` (profile images).
pub fn users(root: &Path) -> Vec<SteamUser> {
    let ids = account_ids(root);
    let login_users = read_login_users(root);
    let mut out = Vec::new();
    for id_str in &ids {
        let id3: u64 = match id_str.parse() {
            Ok(v) => v,
            Err(_) => continue,
        };
        let id64 = id3 + STEAMID64_BASE;
        let id64_str = id64.to_string();

        let persona = login_users
            .get(&id64_str)
            .cloned()
            .unwrap_or_else(|| id_str.clone());

        let avatar = root.join(format!("config/avatarcache/{id64_str}.png"));
        let avatar_path = if avatar.is_file() { Some(avatar) } else { None };

        out.push(SteamUser {
            account_id: id_str.clone(),
            steam_id64: id64_str,
            persona_name: persona,
            avatar_path,
        });
    }
    out
}

fn read_login_users(root: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let path = root.join("config/loginusers.vdf");
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(_) => return map,
    };
    let doc = match vdf::parse(&text) {
        Ok(d) => d,
        Err(_) => return map,
    };
    let Some(users_obj) = vdf::get_obj(&doc, "users") else {
        return map;
    };
    for (steam_id64, value) in users_obj {
        if let Some(user) = value.as_obj() {
            if let Some(name) = vdf::get_str(user, "personaname") {
                map.insert(steam_id64.clone(), name.to_owned());
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_acf(steamapps: &Path, app_id: u64, name: &str, install_dir: &str) {
        let acf = format!(
            "\"AppState\"\n{{\n\t\"appid\"\t\t\"{app_id}\"\n\t\"name\"\t\t\"{name}\"\n\t\"installdir\"\t\t\"{install_dir}\"\n}}\n"
        );
        fs::write(steamapps.join(format!("appmanifest_{app_id}.acf")), acf).unwrap();
        fs::create_dir_all(steamapps.join("common").join(install_dir)).unwrap();
    }

    #[test]
    fn current_account_is_the_most_recent_login_not_the_lowest_id() {
        let users = |a: &str, b: &str| {
            format!(
                "\"users\"\n{{\n \"76561199251892961\"\n {{\n \"MostRecent\" \"{a}\"\n \"timestamp\" \"200\"\n }}\n \"76561198018214427\"\n {{\n \"MostRecent\" \"{b}\"\n \"timestamp\" \"100\"\n }}\n}}\n"
            )
        };
        assert_eq!(most_recent_login(&users("0", "1")).as_deref(), Some("57948699"));
        assert_eq!(most_recent_login(&users("1", "0")).as_deref(), Some("1291627233"));
        // No MostRecent flags (older files): the newest timestamp wins.
        let no_flags = "\"users\" { \"76561198018214427\" { \"timestamp\" \"300\" } \"76561199251892961\" { \"timestamp\" \"200\" } }";
        assert_eq!(most_recent_login(no_flags).as_deref(), Some("57948699"));

        let root = std::env::temp_dir().join(format!("yasgm-steam-acct-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for id in ["1291627233", "57948699"] {
            fs::create_dir_all(root.join("userdata").join(id)).unwrap();
        }
        assert_eq!(current_account(&root).as_deref(), Some("1291627233"), "no loginusers.vdf: lowest ID");
        fs::create_dir_all(root.join("config")).unwrap();
        fs::write(root.join("config/loginusers.vdf"), users("0", "1")).unwrap();
        assert_eq!(current_account(&root).as_deref(), Some("57948699"));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn windows_path_spellings_of_one_folder_compare_equal() {
        assert_eq!(
            normalize_windows_path("c:/program files (x86)/steam"),
            normalize_windows_path(r"C:\Program Files (x86)\Steam\")
        );
        assert_ne!(normalize_windows_path("D:/SteamLibrary"), normalize_windows_path("C:/SteamLibrary"));
    }

    #[test]
    fn a_library_listed_twice_yields_each_game_once() {
        let library = std::env::temp_dir().join(format!("yasgm-steam-dup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&library);
        let steamapps = library.join("steamapps");
        fs::create_dir_all(&steamapps).unwrap();
        write_acf(&steamapps, 588650, "Dead Cells", "Dead Cells");
        // The same folder spelled two ways, as on Windows.
        let again = library.join("steamapps").join("..");
        let games = installed_games(&[library.clone(), again.clone()]).unwrap();
        assert_eq!(games.len(), 1);
        assert_eq!(library_key(&library), library_key(&again));
        // And libraryfolders.vdf pointing back at the root doesn't add it.
        fs::write(
            steamapps.join("libraryfolders.vdf"),
            format!("\"libraryfolders\"\n{{\n \"0\"\n {{\n \"path\" \"{}\"\n }}\n}}\n", again.display()),
        )
        .unwrap();
        assert_eq!(libraries(&library).unwrap().len(), 1);
        fs::remove_dir_all(&library).unwrap();
    }

    #[test]
    fn skips_compatibility_tools_and_redistributables() {
        let library = std::env::temp_dir().join(format!("yasgm-steam-lib-{}", std::process::id()));
        let _ = fs::remove_dir_all(&library);
        let steamapps = library.join("steamapps");
        fs::create_dir_all(&steamapps).unwrap();
        write_acf(&steamapps, 2140020, "Stronghold: Definitive Edition", "Stronghold Definitive Edition");
        write_acf(&steamapps, 4628740, "Proton 11.0 (ARM64)", "Proton 11.0 (ARM64)");
        fs::write(steamapps.join("common/Proton 11.0 (ARM64)/toolmanifest.vdf"), "\"manifest\" {}").unwrap();
        write_acf(&steamapps, 228980, "Steamworks Common Redistributables", "Steamworks Shared");

        let games = installed_games(std::slice::from_ref(&library)).unwrap();
        let ids: Vec<u64> = games.iter().map(|g| g.app_id).collect();
        assert_eq!(ids, vec![2140020]);
        fs::remove_dir_all(&library).unwrap();
    }
}
