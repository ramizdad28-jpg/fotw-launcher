// Локальная проверка: `mk <папка> <secret>` печатает подписанный манифест,
// `get <base> <ключ> <pub> <куда>` скачивает по нему.
use fotw_core::*;
use std::sync::{atomic::AtomicBool, Arc};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a[0].as_str() {
        "keys" => { let (s, p) = generate_key(); println!("{s}\n{p}"); }
        "mk" => {
            let dir = std::path::Path::new(&a[1]);
            let mut files = vec![];
            for e in std::fs::read_dir(dir)? {
                let p = e?.path();
                let sha = hash_file(&p, &mut |_| {}).await?;
                files.push(FileEntry { path: p.file_name().unwrap().to_string_lossy().into(), size: p.metadata()?.len(), sha256: sha });
            }
            let m = Manifest { version: a[3].clone(), channel: "alpha".into(), created: "2026-12-16".into(), exe: "game.exe".into(), args: vec![], news: vec![], files };
            println!("{}", serde_json::to_string(&seal(&std::fs::read_to_string(&a[2])?, &m)?)?);
        }
        "get" => {
            let c = Client::new(&a[1], &a[2])?;
            let m = c.manifest("alpha", &a[3]).await?;
            let root = std::path::Path::new(&a[4]);
            let plan = make_plan(root, &m, false, &mut |_| {}).await?;
            println!("версия {} файлов к загрузке {} байт {} удалить {:?}", m.version, plan.download.len(), plan.download_bytes, plan.remove);
            let ok = download(&c, root, &m, &plan, Arc::new(AtomicBool::new(false)), |p| if !p.retry.is_empty() { println!("retry {}", p.retry) }).await?;
            println!("ok={ok}");
        }
        _ => {}
    }
    Ok(())
}
