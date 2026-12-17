//! Цветное меню управления: запускается двойным щелчком по fotw-publish.exe (без аргументов).

use crate::*;
use std::io::Write;

const R: &str = "\x1b[0m";
const B: &str = "\x1b[1m";
const DIM: &str = "\x1b[90m";
const RED: &str = "\x1b[38;5;203m";
const ICE: &str = "\x1b[38;5;153m";
const BONE: &str = "\x1b[38;5;230m";
const OK: &str = "\x1b[38;5;114m";
const WARN: &str = "\x1b[38;5;221m";

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Memo {
    build_dir: Option<String>,
    exe: Option<String>,
}

fn memo_path() -> PathBuf {
    here().join("menu.json")
}
fn memo() -> Memo {
    std::fs::read(memo_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn ask(q: &str, def: Option<&str>) -> String {
    match def {
        Some(d) if !d.is_empty() => print!("{ICE}›{R} {q} {DIM}[{d}]{R}: "),
        _ => print!("{ICE}›{R} {q}: "),
    }
    let _ = std::io::stdout().flush();
    let mut s = String::new();
    let _ = std::io::stdin().read_line(&mut s);
    let s = s.trim().to_string();
    if s.is_empty() {
        def.unwrap_or("").to_string()
    } else {
        s
    }
}

fn yes(q: &str, def: bool) -> bool {
    let a = ask(&format!("{q} (д/н)"), Some(if def { "д" } else { "н" })).to_lowercase();
    a.starts_with('д') || a.starts_with('y') || a.starts_with('l')
}

fn pause() {
    ask(&format!("{DIM}Enter — назад в меню{R}"), None);
}

fn bump(v: &str) -> String {
    let mut parts: Vec<String> = v.split('.').map(String::from).collect();
    if let Some(last) = parts.last_mut() {
        let digits: String = last.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(n) = digits.parse::<u64>() {
            *last = (n + 1).to_string();
        }
    }
    parts.join(".")
}

fn header(server: &Option<Manifest>, keys: Option<(usize, usize)>) {
    print!("\x1b[2J\x1b[H");
    println!();
    println!("   {RED}{B}▲{R}  {BONE}{B}F A L L E N{R}   {DIM}of the wild{R}");
    println!("   {DIM}пульт выкладки · fotw-publish {}{R}", env!("CARGO_PKG_VERSION"));
    println!("   {DIM}──────────────────────────────────────────{R}");
    match server {
        Some(m) => println!(
            "   Сервер: {OK}● в сети{R}   версия {BONE}{B}{}{R}   {DIM}{:.2} ГБ, {} файлов{R}",
            m.version,
            m.total_size() as f64 / 1e9,
            m.files.len()
        ),
        None => println!("   Сервер: {WARN}● версия не найдена или нет связи{R}"),
    }
    if let Some((on, off)) = keys {
        println!("   Ключи игроков: {BONE}{on}{R} действует{}", if off > 0 { format!(", {DIM}{off} отозвано{R}") } else { String::new() });
    }
    if let Some(n) = server.as_ref().and_then(|m| m.news.first()) {
        println!("   Новость: {DIM}{} — {}{R}", n.version, n.text);
    }
    println!();
}

fn item(k: &str, t: &str, d: &str) {
    println!("   {RED}{B}{k}{R}  {BONE}{t:<26}{R} {DIM}{d}{R}");
}

pub async fn run() -> Result<()> {
    let _ = enable_ansi_support::enable_ansi_support();
    loop {
        let (server, keys) = match load_config().and_then(|c| bucket(&c)) {
            Ok(b) => {
                let m = current_manifest(&b, "alpha").await.ok().flatten();
                let k = load_keys(&b).await.ok().map(|k| {
                    let on = k.keys.values().filter(|v| !v.revoked).count();
                    (on, k.keys.len() - on)
                });
                (m, k)
            }
            Err(e) => {
                header(&None, None);
                println!("   {RED}{e:#}{R}");
                pause();
                return Ok(());
            }
        };
        header(&server, keys);
        item("1", "Выложить новую версию", "загрузить сборку игры");
        item("2", "Исправить новость", "текст последней версии или удалить");
        item("3", "Скачать отчёты F9", "в папку BugReports");
        item("4", "Выдать ключ игроку", "новый личный ключ");
        item("5", "Отозвать ключ", "перестанет работать через минуту");
        item("6", "Список ключей", "");
        item("7", "Очистить старые версии", "освободить место в R2");
        item("8", "Ключи Bonfire", "голосовой чат: выдать, отозвать, список");
        item("0", "Выход", "");
        println!();
        let c = ask("Выбери пункт", None);
        println!();
        let r = match c.as_str() {
            "1" => publish_flow(&server).await,
            "2" => {
                println!("   {DIM}Пример: Починил погоню; Новый звук ветра; Меньше лагов{R}");
                println!("   {DIM}Каждый кусок между ; станет отдельным пунктом. Минус (-) удалит новость.{R}\n");
                let t = ask("Новый текст", None);
                if t.is_empty() { Ok(()) } else { set_news(&t).await }
            }
            "3" => reports(&[]).await,
            "4" => {
                let n = ask("Имя игрока (латиницей)", None);
                if n.is_empty() { Ok(()) } else { add_key(&n).await }
            }
            "5" => {
                let n = ask("Чей ключ отозвать", None);
                if n.is_empty() { Ok(()) } else { revoke_key(&n).await }
            }
            "6" => list_keys().await,
            "7" => gc("alpha".into()).await,
            "8" => bonfire_menu().await,
            "0" | "q" | "й" => return Ok(()),
            _ => continue,
        };
        if let Err(e) = r {
            println!("\n   {RED}Ошибка: {e:#}{R}");
        } else {
            println!("\n   {OK}Готово.{R}");
        }
        pause();
    }
}

async fn publish_flow(server: &Option<Manifest>) -> Result<()> {
    let mut mm = memo();
    let dir = ask("Папка сборки", Some(mm.build_dir.as_deref().unwrap_or("D:\\Builds\\Windows")));
    if !Path::new(&dir).is_dir() {
        bail!("нет папки {dir}");
    }
    let next = server.as_ref().map(|m| bump(&m.version)).unwrap_or_else(|| "0.0.1".into());
    let version = ask("Номер версии", Some(&next));
    let exe = ask("Файл игры .exe", Some(mm.exe.as_deref().unwrap_or("FallenOfTheWild.exe")));
    let news = loop {
        let n = ask("Что изменилось (пункты через ;)", None);
        if !n.is_empty() {
            break n;
        }
        println!("   {WARN}Напиши хотя бы пару слов, их увидят игроки.{R}");
    };
    println!("\n   {BONE}{version}{R} из {DIM}{dir}{R}\n   {DIM}{news}{R}\n");
    if !yes("Выкладываем?", true) {
        return Ok(());
    }
    mm.build_dir = Some(dir.clone());
    mm.exe = Some(exe.clone());
    let _ = std::fs::write(memo_path(), serde_json::to_vec(&mm)?);
    let args: Vec<String> = ["upload", &dir, "--version", &version, "--exe", &exe, "--news", &news].iter().map(|s| s.to_string()).collect();
    upload(&args).await?;
    if yes("Удалить с сервера файлы старых версий?", true) {
        gc("alpha".into()).await?;
    }
    Ok(())
}

async fn bonfire_menu() -> Result<()> {
    println!("   {ICE}{B}Bonfire{R} {DIM}· голосовой чат, ключи отдельные от игры{R}\n");
    item("1", "Выдать ключ другу", "личный ключ для входа в чат");
    item("2", "Отозвать ключ", "чат отключит его в течение минуты");
    item("3", "Список ключей", "");
    println!();
    match ask("Выбери пункт", None).as_str() {
        "1" => {
            let n = ask("Имя в чате", None);
            if n.is_empty() {
                return Ok(());
            }
            let admin = yes("Сделать админом (каналы, удаление сообщений)?", false);
            bonfire::add(&n, admin).await
        }
        "2" => {
            let n = ask("Чей ключ отозвать", None);
            if n.is_empty() { Ok(()) } else { bonfire::revoke(&n).await }
        }
        "3" => bonfire::list().await,
        _ => Ok(()),
    }
}
