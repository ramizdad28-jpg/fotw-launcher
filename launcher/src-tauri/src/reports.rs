//! Отчёты F9: игра пишет png+txt в <игра>/FallenOfTheWild/Saved/BugReports.
//! Лаунчер находит новые, сжимает скриншот в JPG и отправляет на сервер по ключу игрока.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};

const MAX_JPG: usize = 500_000;
const MAX_TXT: u64 = 1_000_000;

fn dir(root: &Path) -> PathBuf {
    root.join("FallenOfTheWild").join("Saved").join("BugReports")
}

fn sent_path(root: &Path) -> PathBuf {
    root.join(fotw_core::STATE_DIR).join("sent_reports.json")
}

fn load_sent(root: &Path) -> BTreeSet<String> {
    std::fs::read(sent_path(root)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_sent(root: &Path, s: &BTreeSet<String>) {
    let p = sent_path(root);
    let _ = std::fs::create_dir_all(p.parent().unwrap());
    let _ = std::fs::write(p, serde_json::to_vec(s).unwrap_or_default());
}

fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || "_.-".contains(c) { c } else { '_' }).take(80).collect()
}

/// Скриншот в JPG до ~500 КБ: уменьшаем ширину и качество, пока не влезет.
fn to_jpg(p: &Path) -> Option<Vec<u8>> {
    let img = image::open(p).ok()?;
    for (w, q) in [(1920, 82), (1600, 78), (1280, 74), (1024, 70), (800, 65)] {
        let im = if img.width() > w { img.resize(w, w * 2, image::imageops::FilterType::Triangle) } else { img.clone() };
        let mut out = Cursor::new(Vec::new());
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, q).encode_image(&im.to_rgb8()).ok()?;
        if out.get_ref().len() <= MAX_JPG {
            return Some(out.into_inner());
        }
    }
    None
}

/// Находит неотправленные отчёты и отправляет до `max` штук. Возвращает число отправленных.
pub async fn send_new(c: &fotw_core::Client, root: &Path, max: usize) -> Result<usize, String> {
    let (Ok(base), Ok(folder)) = (root.canonicalize(), dir(root).canonicalize()) else { return Ok(0) };
    if !folder.starts_with(&base) { return Ok(0); }
    let Ok(rd) = std::fs::read_dir(folder) else { return Ok(0) };
    // Группируем файлы по имени без расширения: один отчёт = скриншот + текст.
    let mut groups: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for e in rd.flatten() {
        let p = e.path();
        let Some(stem) = p.file_stem().map(|s| s.to_string_lossy().to_string()) else { continue };
        let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if ["png", "jpg", "jpeg", "txt", "log"].contains(&ext.as_str()) && e.file_type().is_ok_and(|t| t.is_file()) {
            groups.entry(stem).or_default().push(p);
        }
    }
    let mut sent = load_sent(root);
    let mut n = 0;
    for (stem, files) in groups {
        if n >= max {
            break;
        }
        if sent.contains(&stem) {
            continue;
        }
        // Игра может ещё дописывать отчёт: ждём, пока файлам будет хотя бы 10 секунд.
        let fresh = files.iter().any(|f| {
            f.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map(|d| d.as_secs() < 10).unwrap_or(true)
        });
        if fresh {
            continue;
        }
        let id = clean(&stem);
        for f in &files {
            let ext = f.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            let (body, name) = if ext == "png" || ext == "jpg" || ext == "jpeg" {
                match to_jpg(f) {
                    Some(b) => (b, format!("{id}.jpg")),
                    None => continue,
                }
            } else {
                if f.metadata().map(|m| m.len()).unwrap_or(0) > MAX_TXT {
                    continue;
                }
                (std::fs::read(f).map_err(|e| e.to_string())?, format!("{id}.{ext}"))
            };
            let url = format!("{}/v1/reports/{id}/{name}", c.base);
            let r = c.http.put(&url).bearer_auth(&c.key).body(body).send().await.map_err(|e| e.to_string())?;
            match r.status().as_u16() {
                200 | 201 => {}
                413 => {} // слишком большой файл: пропускаем его, остальное отправляем
                429 => return Ok(n), // лимит: продолжим позже
                s => return Err(format!("сервер ответил {s}")),
            }
        }
        sent.insert(stem);
        save_sent(root, &sent);
        n += 1;
    }
    Ok(n)
}
