//! Klip kütüphanesi: klasör taraması ve küçük resim iş parçacığı.
use crate::engine::gpu::Gpu;
use crate::engine::recorder::is_auto;
use crate::media::image::{self, Image};
use crate::media::mp4::probe;
use crate::util::{cache_dir, log};
use egui::{Color32, ColorImage, TextureHandle, TextureOptions};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

#[derive(Clone, Debug)]
pub struct Clip {
    pub path: PathBuf,
    pub name: String,
    pub game: String,
    pub dur: f64,
    pub size: u64,
    pub time: SystemTime,
    /// Tepkiden kendiliğinden alındı
    pub auto: bool,
}

enum Thumb {
    Loading,
    Ready(TextureHandle, u64),
    Failed,
}

pub struct Library {
    pub clips: Vec<Clip>,
    /// Oyunlar ve klip sayıları, çoktan aza
    pub games: Vec<(String, usize)>,
    /// Tarama sürüyor; `clips` eksik olabilir
    pub loading: bool,
    /// Yalnızca bu klipler (oyun sonu özeti penceresi klasörü taramaz)
    pub only: Option<Vec<PathBuf>>,
    /// Klipler ve taramanın bitip bitmediği
    rx: Option<Receiver<(Vec<Clip>, bool)>>,
    thumbs: HashMap<PathBuf, Thumb>,
    want: Sender<(PathBuf, f64, Option<f64>)>,
    got: Receiver<(PathBuf, Option<ColorImage>)>,
}

pub fn to_color(i: &Image) -> ColorImage {
    ColorImage::new([i.w as usize, i.h as usize], i.bgra.chunks_exact(4).map(|p| Color32::from_rgba_premultiplied(p[2], p[1], p[0], p[3])).collect())
}

/// En uzun kalan parçanın ortası
pub fn middle(kept: &[(f64, f64)]) -> Option<f64> {
    kept.iter().max_by(|a, b| (a.1 - a.0).total_cmp(&(b.1 - b.0))).map(|s| (s.0 + s.1) / 2.0)
}

/// Dosyanın kendisi açılmadan bilinmeyenler
type Read = (f64, u64, SystemTime);

/// Daha önce okunmuş klip; dosyanın klasördeki boyutu ve tarihi değişmedikçe yeniden açılmaz.
#[derive(Serialize, Deserialize, Clone)]
struct Known {
    listed: (u64, u64),
    dur: f64,
    size: u64,
    time: u64,
}
type Book = HashMap<PathBuf, Known>;

fn nanos(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos() as u64
}

fn book() -> PathBuf {
    cache_dir().join("klipler.json")
}

fn read(p: &Path) -> Option<Read> {
    #[cfg(feature = "uitest")]
    if let Some(ms) = std::env::var("RUSTMOMENT_YAVAS").ok().and_then(|v| v.parse().ok()) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    // Yazımı süren kayıtların üstbilgisi olmaz ve listelenmez
    let (m, i) = (std::fs::metadata(p).ok()?, probe(p).ok()?);
    (i.width != 0).then(|| (i.duration, m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH)))
}

fn is_clip(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
}

fn clip(path: PathBuf, game: &str, (dur, size, time): Read) -> Clip {
    let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    Clip { auto: is_auto(&name), name, game: crate::lang::folder(game).into(), dur, size, time, path }
}

/// Klasörü tarar. Virüs tarayıcısı her dosyayı açılışta bekletebildiğinden binlerce klip çok uzun sürebilir:
/// bilinenler dosyaları açılmadan hemen gösterilir, kalanlar yeniden eskiye okundukça eklenir.
/// `show` eksik listeyi alır; `false` dönerse tarama bırakılır ve `None` döner.
fn list(dir: &Path, book: &mut Book, read: impl Fn(&Path) -> Option<Read>, mut show: impl FnMut(Vec<Clip>) -> bool) -> Option<Vec<Clip>> {
    let mut all = vec![];
    let mut add = |e: std::fs::DirEntry, game: &str| {
        let p = e.path();
        let link = e.file_type().is_ok_and(|t| t.is_symlink());
        if let (true, Ok(m)) = (is_clip(&p), if link { std::fs::metadata(&p) } else { e.metadata() }) {
            all.push((p, game.to_string(), (m.len(), m.modified().map_or(0, nanos))));
        }
    };
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            let g = e.file_name().to_string_lossy().into_owned();
            for f in std::fs::read_dir(&p).into_iter().flatten().flatten() {
                add(f, &g);
            }
        } else {
            add(e, tr!("Diğer", "Other"));
        }
    }
    all.sort_by_key(|f| std::cmp::Reverse(f.2 .1));
    let (mut v, mut new) = (vec![], vec![]);
    let mut kept = Book::new();
    for (p, g, listed) in all {
        match book.remove(&p).filter(|k| k.listed == listed) {
            Some(k) => {
                v.push(clip(p.clone(), &g, (k.dur, k.size, SystemTime::UNIX_EPOCH + Duration::from_nanos(k.time))));
                kept.insert(p, k);
            }
            None => new.push((p, g, listed)),
        }
    }
    // Silinen kliplerin notu kalmaz
    *book = kept;
    let sorted = |v: &mut Vec<Clip>| v.sort_by(|a, b| b.time.cmp(&a.time));
    sorted(&mut v);
    if !new.is_empty() && !v.is_empty() && !show(v.clone()) {
        return None;
    }
    let mut last = Instant::now();
    for (p, g, listed) in new {
        if let Some(r) = read(&p) {
            book.insert(p.clone(), Known { listed, dur: r.0, size: r.1, time: nanos(r.2) });
            v.push(clip(p, &g, r));
        }
        if last.elapsed() > Duration::from_millis(200) {
            sorted(&mut v);
            if !show(v.clone()) {
                return None;
            }
            last = Instant::now();
        }
    }
    sorted(&mut v);
    Some(v)
}

pub fn scan(dir: &Path) -> Vec<Clip> {
    list(dir, &mut Book::new(), read, |_| true).unwrap_or_default()
}

/// Önceki taramaların notuyla tarar ve notu günceller.
fn scan_known(dir: &Path, show: impl FnMut(Vec<Clip>) -> bool) -> Option<Vec<Clip>> {
    // Üst üste istenen taramalar sıraya girer; sonraki, öncekinin okuduklarından sürer
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let old = std::fs::read(book()).unwrap_or_default();
    let mut b: Book = serde_json::from_slice(&old).unwrap_or_default();
    let before = b.len();
    let news = std::cell::Cell::new(false);
    let r = list(dir, &mut b, |p| { news.set(true); read(p) }, show);
    if news.get() || b.len() != before {
        let tmp = book().with_extension(format!("{}.tmp", std::process::id()));
        if let Err(e) = serde_json::to_vec(&b).map_err(std::io::Error::other).and_then(|d| std::fs::write(&tmp, d)).and_then(|_| std::fs::rename(&tmp, book())) {
            log(&format!("klip listesi notu yazılamadı: {e}"));
        }
    }
    r
}

impl Library {
    pub fn new(ctx: &egui::Context, gpu: &Gpu) -> Self {
        let (want, jobs) = channel::<(PathBuf, f64, Option<f64>)>();
        let (tx, got) = channel();
        let (g, c) = (gpu.clone(), ctx.clone());
        std::thread::spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            // Son istenen önce: hızlı kaydırınca ekrandakiler geçilenleri beklemesin
            let mut todo = vec![];
            loop {
                if todo.is_empty() {
                    let Ok(j) = jobs.recv() else { break };
                    todo.push(j);
                }
                todo.extend(jobs.try_iter());
                let Some((p, d, at)) = todo.pop() else { continue };
                let i = image::thumbnail(&g, &p, d, at).map(|i| to_color(&i)).ok();
                if tx.send((p, i)).is_err() {
                    break;
                }
                c.request_repaint();
            }
        });
        Self { clips: vec![], games: vec![], loading: false, only: None, rx: None, thumbs: HashMap::new(), want, got }
    }

    pub fn refresh(&mut self, ctx: &egui::Context, dir: &str) {
        let (tx, rx) = channel();
        let (d, c, only) = (PathBuf::from(dir), ctx.clone(), self.only.clone());
        self.loading = true;
        self.rx = Some(rx);
        std::thread::spawn(move || {
            let show = |v, done| {
                let r = tx.send((v, done)).is_ok();
                c.request_repaint();
                r
            };
            let v = match only {
                Some(v) => Some(v.into_iter().filter(|p| is_clip(p)).filter_map(|p| {
                    let g = p.parent()?.file_name()?.to_string_lossy().into_owned();
                    let r = read(&p)?;
                    Some(clip(p, &g, r))
                }).collect()),
                None => scan_known(&d, |v| show(v, false)),
            };
            if let Some(v) = v {
                show(v, true);
            }
        });
    }

    /// Liste yenilendiyse `true`
    pub fn poll(&mut self, ctx: &egui::Context) -> bool {
        let mut fresh = false;
        // Birikenlerin yalnız sonuncusu gerekir
        let mut got = None;
        while let Some(r) = self.rx.as_ref().map(|r| r.try_recv()) {
            match r {
                Ok((v, done)) => {
                    got = Some(v);
                    if !done {
                        continue;
                    }
                }
                Err(TryRecvError::Empty) => break,
                // Tarama yarıda kaldıysa "yükleniyor" yazısı takılı kalmasın
                Err(TryRecvError::Disconnected) => {}
            }
            self.loading = false;
            self.rx = None;
        }
        if let Some(v) = got {
            self.games.clear();
            for c in &v {
                match self.games.iter_mut().find(|g| g.0 == c.game) {
                    Some(g) => g.1 += 1,
                    None => self.games.push((c.game.clone(), 1)),
                }
            }
            self.games.sort_by(|a, b| b.1.cmp(&a.1));
            self.clips = v;
            fresh = true;
            if !self.loading {
                self.thumbs.retain(|p, _| self.clips.iter().any(|c| c.path == *p));
            }
        }
        let now = ctx.cumulative_pass_nr();
        while let Ok((p, i)) = self.got.try_recv() {
            let t = match i {
                Some(i) => Thumb::Ready(ctx.load_texture("k", i, TextureOptions::LINEAR), now),
                None => Thumb::Failed,
            };
            self.thumbs.insert(p, t);
        }
        // Ekranda olmayan resimleri bellekte biriktirme
        if self.thumbs.len() > 24 {
            self.thumbs.retain(|_, t| !matches!(t, Thumb::Ready(_, u) if now > *u + 120));
        }
        fresh
    }

    /// Resim yeniden alınsın
    pub fn forget(&mut self, p: &Path) {
        self.thumbs.remove(p);
    }

    /// `kept`: kesilen klibin kalan parçaları; resim oradan alınır
    pub fn thumb(&mut self, ctx: &egui::Context, c: &Clip, kept: &[(f64, f64)]) -> Option<egui::TextureId> {
        match self.thumbs.get_mut(&c.path) {
            Some(Thumb::Ready(t, u)) => {
                *u = ctx.cumulative_pass_nr();
                Some(t.id())
            }
            Some(_) => None,
            None => {
                self.thumbs.insert(c.path.clone(), Thumb::Loading);
                let _ = self.want.send((c.path.clone(), c.dur, middle(kept)));
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_clips_open_no_files() {
        let dir = std::env::temp_dir().join(format!("rustmoment-liste-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Oyun")).unwrap();
        for n in 0..6 {
            std::fs::write(dir.join("Oyun").join(format!("{n}.mp4")), vec![0; n + 1]).unwrap();
        }
        std::fs::write(dir.join("Oyun").join("not.txt"), "x").unwrap();
        let opened = std::cell::RefCell::new(vec![]);
        // Yavaş açılan dosyalar: liste bitmeden de klipler görünür
        let slow = |p: &Path| {
            opened.borrow_mut().push(p.file_name().unwrap().to_string_lossy().into_owned());
            std::thread::sleep(Duration::from_millis(110));
            let m = std::fs::metadata(p).unwrap();
            (m.len() != 6).then(|| (5.0, m.len(), m.modified().unwrap()))
        };
        let mut b = Book::new();
        let mut seen = vec![];
        let v = list(&dir, &mut b, slow, |v| { seen.push(v.len()); true }).unwrap();
        assert_eq!((v.len(), opened.borrow().len()), (5, 6));
        assert!(seen.len() >= 2 && seen[0] < 5, "{seen:?}");
        assert!(v.windows(2).all(|w| w[0].time >= w[1].time) && v.iter().all(|c| c.game == "Oyun" && c.dur == 5.0));

        // İkinci açılış: yalnız okunamamış olan yeniden denenir
        opened.borrow_mut().clear();
        let mut b: Book = serde_json::from_slice(&serde_json::to_vec(&b).unwrap()).unwrap();
        let again = list(&dir, &mut b, slow, |_| true).unwrap();
        assert_eq!(*opened.borrow(), ["5.mp4"]);
        assert_eq!(again.iter().map(|c| (&c.path, c.size, c.time)).collect::<Vec<_>>(), v.iter().map(|c| (&c.path, c.size, c.time)).collect::<Vec<_>>());

        // Değişen yeniden okunur, silinen listeden de nottan da çıkar
        opened.borrow_mut().clear();
        std::fs::remove_file(dir.join("Oyun").join("0.mp4")).unwrap();
        std::fs::write(dir.join("Oyun").join("1.mp4"), vec![0; 50]).unwrap();
        let v = list(&dir, &mut b, slow, |_| true).unwrap();
        assert_eq!((v.len(), b.len()), (4, 4));
        assert!(opened.borrow().iter().any(|n| n == "1.mp4") && v.iter().any(|c| c.size == 50));

        // Bırakılan tarama durur ama okudukları boşa gitmez
        let mut b = Book::new();
        assert!(list(&dir, &mut b, slow, |_| false).is_none());
        assert!(!b.is_empty() && b.len() < 4);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
