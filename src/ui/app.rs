//! Uygulama durumu, gezinme çubuğu, arka plan işleri.
use super::dialogs::Dialog;
use super::editor::{Editor, Exit};
use super::library::{Clip, Library};
use super::meta::MetaStore;
use super::mic::MicTest;
use super::montage::Montage;
use super::recap::Recap;
use super::theme::*;
use crate::config::Config;
use crate::daemon::detect::Window as Proc;
use crate::discord::Progress;
use crate::engine::audio::{Device, SpeakerMeter};
use crate::engine::gpu::Gpu;
use crate::media::export::Edit;
use crate::ipc::{self, Cmd, Shared, State, Status};
use crate::session::Session;
use crate::util::{log, spawn_self, Res};
use egui::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Page {
    Clips,
    Capture,
    Auto,
    Mic,
    Games,
    Share,
    General,
}

pub struct Job {
    pub label: String,
    pub pr: Arc<Progress>,
    pub rx: Receiver<Res<String>>,
    /// Başarılı olunca paylaşım geçmişine yazılır
    pub share: Option<(PathBuf, String)>,
}

pub struct Note {
    pub text: String,
    pub err: bool,
    pub born: Instant,
    pub until: Instant,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Pick {
    ClipsDir,
    GameExe,
    /// Klibe eklenecek resim
    Image,
    /// Montaj müziği
    Music,
    /// Klibe eklenecek ses efekti
    Sound,
}

pub struct App {
    pub ctx: Context,
    pub gpu: Gpu,
    pub hwnd: isize,
    pub cfg: Config,
    saved: Config,
    shared: Option<Shared>,
    pub status: Status,
    pub alive: bool,
    alive_at: Instant,
    pub finding: Option<Receiver<Res<crate::steelseries::Found>>>,
    /// Bu bilgisayarda SteelSeries Moments var
    pub steelseries: bool,
    /// İndirilmiş, yeniden başlatmayı bekleyen sürüm
    fresh: Option<String>,
    /// Yeni sürümle yeniden başlatılsın
    pub renew: bool,
    pub page: Page,
    pub lib: Library,
    pub filter: String,
    pub search: String,
    pub sort: usize,
    pub fav_only: bool,
    pub auto_only: bool,
    /// Gösterilen oyun sonu özeti
    pub session: Option<Recap>,
    /// Yalnızca özet için açılan küçük pencere
    pub small: bool,
    pub meta: MetaStore,
    pub editor: Option<Editor>,
    /// Kaydedilmeden kapatılan düzenlemeler
    pub drafts: HashMap<PathBuf, Edit>,
    /// Montaj için seçilen klipler, sırasıyla; `None`: seçim kapalı
    pub picked: Option<Vec<PathBuf>>,
    /// Son montaj; ekranı kapansa da sahneleri durur
    pub montage: Option<Montage>,
    pub montage_open: bool,
    pub fullscreen: bool,
    pub natives: HashMap<u64, ID3D11ShaderResourceView>,
    pub dialog: Option<Dialog>,
    pub job: Option<Job>,
    pub notes: Vec<Note>,
    pub mics: Vec<Device>,
    pub speakers: Vec<Device>,
    /// Seçili hoparlörlerin seviye göstergeleri (Ses, Sohbet)
    pub meters: [(String, Option<SpeakerMeter>); 2],
    pub mic: Option<MicTest>,
    pub procs: Vec<Proc>,
    pub icons: super::appicon::AppIcons,
    pub binding: Option<u8>,
    picker: Option<(Pick, Receiver<Option<PathBuf>>)>,
    close_warned: Option<Instant>,
    /// Açık pencerenin türü ve açılış anı; kapanınca kaybolurken çizilen yeri
    pub dialog_at: Option<(std::mem::Discriminant<Dialog>, Instant)>,
    pub ghost: Option<(Rect, Instant)>,
    /// Logodaki gözün son kırpılışı
    blink: Instant,
    /// Alttaki büyük gözün tıklanınca kırpılışı
    wink: Option<Instant>,
}

impl App {
    pub fn new(ctx: Context, gpu: Gpu, hwnd: HWND, session: Option<Session>) -> Self {
        let cfg = Config::load();
        // Taramadan önce okunur: yoksa ilk karede klip sayısı değişmiş görünür ve tarama baştan başlar
        let shared = Shared::open();
        let status = shared.as_ref().map(|s| s.read()).unwrap_or_default();
        let mut lib = Library::new(&ctx, &gpu);
        lib.only = session.as_ref().map(|s| s.clips.clone());
        lib.refresh(&ctx, &cfg.clips_dir);
        // Paylaşım için üretilen geçici dosyaları temizle
        std::thread::spawn(|| {
            for e in std::fs::read_dir(share_dir()).into_iter().flatten().flatten() {
                let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|d| d > Duration::from_secs(24 * 3600));
                if old {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        });
        let page = match std::env::var("RUSTMOMENT_PAGE").as_deref() {
            Ok("capture") => Page::Capture,
            Ok("auto") => Page::Auto,
            Ok("mic") => Page::Mic,
            Ok("games") => Page::Games,
            Ok("share") => Page::Share,
            Ok("general") => Page::General,
            _ => Page::Clips,
        };
        Self {
            ctx,
            gpu,
            hwnd: hwnd.0 as isize,
            saved: cfg.clone(),
            cfg,
            shared,
            status,
            alive: true,
            alive_at: Instant::now(),
            finding: None,
            steelseries: crate::steelseries::present(),
            fresh: None,
            renew: false,
            page,
            lib,
            filter: String::new(),
            search: String::new(),
            sort: 0,
            fav_only: false,
            auto_only: false,
            small: session.is_some(),
            session: session.map(Recap::new),
            meta: MetaStore::load(),
            editor: None,
            drafts: HashMap::new(),
            picked: None,
            montage: None,
            montage_open: false,
            fullscreen: false,
            natives: HashMap::new(),
            dialog: None,
            job: None,
            notes: vec![],
            mics: vec![],
            speakers: vec![],
            meters: Default::default(),
            mic: None,
            procs: vec![],
            icons: Default::default(),
            binding: None,
            picker: None,
            close_warned: None,
            dialog_at: None,
            ghost: None,
            blink: Instant::now(),
            wink: None,
        }
    }

    pub fn note(&mut self, t: impl Into<String>, err: bool) {
        let text = t.into();
        log(&text);
        self.notes.push(Note { text, err, born: Instant::now(), until: Instant::now() + Duration::from_secs(if err { 8 } else { 4 }) });
    }

    pub fn can_close(&mut self) -> bool {
        if self.job.is_some() && self.close_warned.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
            self.close_warned = Some(Instant::now());
            self.note(tr!("Aktarma sürüyor. İptal edip çıkmak için yeniden kapatın.", "A task is still running. Close again to cancel it and quit."), true);
            return false;
        }
        if let Some(j) = self.job.take() {
            j.pr.cancel.store(true, Ordering::Relaxed);
            let _ = j.rx.recv_timeout(Duration::from_secs(5));
            self.meta.import();
        }
        if let Some(e) = self.editor.take() {
            self.keep_edit(&e);
        }
        self.commit_drops();
        self.store();
        self.meta.save();
        true
    }

    fn store(&mut self) {
        if self.cfg != self.saved {
            match self.cfg.save() {
                Ok(()) => {
                    self.saved = self.cfg.clone();
                    crate::lang::set(self.cfg.lang);
                    ipc::send(Cmd::ReloadConfig);
                }
                Err(e) => {
                    self.saved = self.cfg.clone();
                    self.note(trf!("Ayarlar kaydedilemedi: {e}", "Could not save settings: {e}"), true);
                }
            }
        }
    }

    pub fn run_job(&mut self, label: &str, f: impl FnOnce(&Progress) -> Res<String> + Send + 'static) {
        if self.job.is_some() {
            self.note(tr!("Önce süren aktarmanın bitmesini bekleyin", "Wait for the current task to finish first"), true);
            return;
        }
        let pr = Arc::new(Progress::default());
        let (tx, rx) = channel();
        let (p, c) = (pr.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            let _ = tx.send(f(&p));
            c.request_repaint();
        });
        self.job = Some(Job { label: label.into(), pr, rx, share: None });
    }

    /// SteelSeries kliplerini arka planda arar; bulununca onay penceresi açılır.
    pub fn find_steelseries(&mut self) {
        if self.finding.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let (d, c) = (PathBuf::from(&self.cfg.clips_dir), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(crate::steelseries::find(&d));
            c.request_repaint();
        });
        self.finding = Some(rx);
    }

    pub fn pick(&mut self, what: Pick) {
        let (tx, rx) = channel();
        let (h, c) = (self.hwnd, self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(super::dialogs::file_dialog(h, what));
            c.request_repaint();
        });
        self.picker = Some((what, rx));
    }

    /// Kesim ve ses düzeyleri program kapansa da kalır, galeride de görünür.
    pub fn keep_edit(&mut self, e: &Editor) {
        let old = self.meta.get(&e.path);
        let mut m = old.clone();
        m.keep(e.edited().as_ref(), e.length());
        if m.kept() != old.kept() {
            self.lib.forget(&e.path);
        }
        if m != old {
            self.meta.edit(&e.path, |x| *x = m);
        }
    }

    pub fn open_editor(&mut self, c: &Clip) {
        match Editor::open(self, c) {
            Ok(e) => {
                self.meta.watched(&c.path);
                self.editor = Some(e);
            }
            Err(e) => self.note(trf!("Klip açılamadı: {e}", "Could not open clip: {e}"), true),
        }
    }

    /// Düzenleyici ve montaj büyük pencere ister
    pub fn wants_big(&self) -> bool {
        !self.small || self.editor.is_some() || self.montage_open
    }

    /// Galeride görünen kliplerin sırası
    pub fn visible(&self) -> Vec<usize> {
        let c = &self.lib.clips;
        if let Some(s) = &self.session {
            // Özette oynanış sırasıyla
            return (0..c.len()).rev().filter(|&i| s.has(&super::meta::key(&c[i].path))).collect();
        }
        let q = self.search.to_lowercase();
        let mut v: Vec<usize> = (0..c.len())
            .filter(|&i| (self.filter.is_empty() || c[i].game == self.filter) && (!self.fav_only || self.meta.fav(&c[i].path)) && (!self.auto_only || c[i].auto) && (q.is_empty() || c[i].name.to_lowercase().contains(&q)))
            .collect();
        match self.sort {
            1 => v.reverse(),
            2 => v.sort_by(|&a, &b| c[b].dur.total_cmp(&c[a].dur)),
            3 => v.sort_by(|&a, &b| c[b].size.cmp(&c[a].size)),
            _ => {}
        }
        v
    }

    /// Klibi seçime ekler ya da çıkarır; seçim kapalıysa açar.
    pub fn toggle_pick(&mut self, p: &Path) {
        let v = self.picked.get_or_insert_default();
        if let Some(i) = v.iter().position(|x| x == p) {
            v.remove(i);
        } else {
            v.push(p.into());
        }
    }

    /// Shift ile tıklama: son seçilenden bu klibe kadar olanların hepsini ekler.
    pub fn pick_range(&mut self, p: &Path) {
        let list = self.visible();
        let at = |p: &Path| list.iter().position(|&i| self.lib.clips[i].path == p);
        let ends = self.picked.as_ref().and_then(|v| v.last()).and_then(|q| at(q)).zip(at(p));
        let Some((a, b)) = ends else { return self.toggle_pick(p) };
        let mut new: Vec<PathBuf> = list[a.min(b)..=a.max(b)].iter().map(|&i| self.lib.clips[i].path.clone()).collect();
        if a > b {
            new.reverse();
        }
        let v = self.picked.get_or_insert_default();
        new.retain(|x| !v.contains(x));
        v.append(&mut new);
    }

    pub fn neighbour(&self, p: &Path, d: isize) -> Option<Clip> {
        let v = self.visible();
        let i = v.iter().position(|&i| self.lib.clips[i].path == p)?.checked_add_signed(d)?;
        v.get(i).map(|&i| self.lib.clips[i].clone())
    }

    fn poll(&mut self) {
        if let Some(s) = self.shared.as_ref().map(|s| s.read()) {
            if s.clips != self.status.clips {
                self.lib.refresh(&self.ctx, &self.cfg.clips_dir);
            }
            // Kısayolla değişen ayar, arayüzdeki eski hâliyle ezilmesin
            if s.modes != self.status.modes && self.cfg.mode == self.saved.mode {
                self.cfg.mode = Config::load().mode;
                self.saved.mode = self.cfg.mode;
            }
            self.status = s;
        }
        if self.alive_at.elapsed() > Duration::from_secs(2) {
            self.alive = ipc::daemon_window().is_some();
            self.fresh = crate::update::ready();
            self.alive_at = Instant::now();
        }
        // Arayüz açıkken biten oyunun özeti, kullanıcı bir işin ortasında değilse burada açılır
        let idle = self.page == Page::Clips && self.session.is_none() && self.editor.is_none() && !self.montage_open && self.dialog.is_none() && self.picked.is_none();
        if idle && Session::waiting() {
            if let Some(s) = Session::take() {
                self.session = Some(Recap::new(s));
                self.lib.refresh(&self.ctx, &self.cfg.clips_dir);
                new_scene(&self.ctx);
            }
        }
        if self.lib.poll(&self.ctx) {
            if let Some(v) = self.picked.as_mut().filter(|_| !self.lib.loading) {
                v.retain(|p| self.lib.clips.iter().any(|c| c.path == *p));
            }
            for c in &mut self.lib.clips {
                c.time = self.meta.time(&c.path).unwrap_or(c.time);
            }
            self.lib.clips.sort_by(|a, b| b.time.cmp(&a.time));
        }
        if let Some(r) = self.job.as_ref().and_then(|j| j.rx.try_recv().ok()) {
            let share = self.job.take().and_then(|j| j.share);
            match r {
                Ok(m) => {
                    if let Some((p, to)) = share {
                        self.meta.shared(&p, to);
                    }
                    self.note(m, false);
                }
                Err(e) => self.note(e, true),
            }
            self.meta.import();
            self.lib.refresh(&self.ctx, &self.cfg.clips_dir);
        }
        if let Some(r) = self.finding.as_ref().and_then(|r| r.try_recv().ok()) {
            self.finding = None;
            match r {
                Ok(f) if f.is_empty() => self.note(trf!("{} SteelSeries klibinin hepsi zaten burada", "All {} SteelSeries clips are already here", f.already), false),
                Ok(f) => self.dialog = Some(super::dialogs::Dialog::Import(Some(f))),
                Err(e) => self.note(e, true),
            }
        }
        if let Some((w, p)) = self.picker.as_ref().and_then(|(w, r)| r.try_recv().ok().map(|p| (*w, p))) {
            self.picker = None;
            if w == Pick::Music {
                if let (Some(m), Some(p)) = (&mut self.montage, p) {
                    m.set_music(p);
                }
            } else if w == Pick::Image {
                if let (Some(e), Some(p)) = (&mut self.editor, p) {
                    if let Err(e) = e.add_image(&p) {
                        self.note(trf!("Resim eklenemedi: {e}", "Could not add picture: {e}"), true);
                    }
                }
            } else if w == Pick::Sound {
                if let (Some(e), Some(p)) = (&mut self.editor, p) {
                    if let Err(e) = e.add_sound_file(&p, &self.cfg) {
                        self.note(trf!("Ses eklenemedi: {e}", "Could not add sound: {e}"), true);
                    }
                }
            } else if let Some(p) = p.map(|p| p.to_string_lossy().into_owned()) {
                match w {
                    Pick::ClipsDir => {
                        self.cfg.clips_dir = p;
                        self.lib.refresh(&self.ctx, &self.cfg.clips_dir);
                    }
                    Pick::Image | Pick::Music | Pick::Sound => {}
                    Pick::GameExe => {
                        self.cfg.games_blocked.retain(|x| !x.eq_ignore_ascii_case(&p));
                        if !self.cfg.games_added.iter().any(|x| x.eq_ignore_ascii_case(&p)) {
                            self.cfg.games_added.push(p);
                        }
                    }
                }
            }
        }
        self.notes.retain(|n| n.until > Instant::now());
    }

    pub fn ui(&mut self, ctx: &Context) {
        self.poll();
        if self.page != Page::Mic || self.editor.is_some() || self.montage_open {
            self.mic = None;
        }
        if let Some(mut e) = self.editor.take() {
            let exit = e.ui(ctx, self);
            if exit.is_some() {
                self.keep_edit(&e);
                if let Some(d) = e.edited() {
                    self.drafts.insert(e.path.clone(), d);
                }
                drop(e);
                self.natives.clear();
                if let Some(Exit::Go(c)) = exit {
                    self.open_editor(&c);
                } else {
                    new_scene(ctx);
                }
                ctx.request_repaint();
            } else {
                self.editor = Some(e);
            }
        } else if self.montage_open {
            self.montage_ui(ctx);
        } else if self.small {
            CentralPanel::default().frame(Frame::NONE.fill(BG).inner_margin(Margin { left: 24, right: 12, top: 18, bottom: 0 })).show(ctx, |ui| self.session_page(ui));
        } else {
            SidePanel::left("nav").exact_width(200.0).resizable(false).show_separator_line(false).frame(Frame::NONE.fill(SIDE).inner_margin(Margin::symmetric(10, 16))).show(ctx, |ui| self.nav(ui));
            CentralPanel::default().frame(Frame::NONE.fill(BG).inner_margin(Margin { left: 28, right: 16, top: 22, bottom: 0 })).show(ctx, |ui| {
                // Her sayfanın kaydırma konumu kendine ait
                ui.push_id(self.page as usize, |ui| match self.page {
                Page::Clips if self.session.is_some() => self.session_page(ui),
                Page::Clips => self.clips_page(ui),
                Page::Capture => self.capture_page(ui),
                Page::Auto => self.auto_page(ui),
                Page::Mic => self.mic_page(ui),
                Page::Games => self.games_page(ui),
                Page::Share => self.share_page(ui),
                Page::General => self.general_page(ui),
                });
            });
        }
        self.dialogs(ctx);
        self.overlays(ctx);
        // Sürüklerken her pikselde diske yazma
        if !ctx.input(|i| i.pointer.any_down()) {
            self.store();
            if !ctx.wants_keyboard_input() {
                self.meta.save();
            }
        }
        let fast = self.job.is_some();
        ctx.request_repaint_after(Duration::from_millis(if fast { 100 } else { 1000 }));
    }

    /// Sol menü: logo ve ad, klipler, "Ayarlar" başlığı altında ayar sayfaları; altta fareye bakan, tıklanınca kırpılan büyük göz
    fn nav(&mut self, ui: &mut Ui) {
        let all = ui.max_rect().expand2(vec2(10.0, 16.0));
        let w = ui.available_width();
        let (r, resp) = ui.allocate_exact_size(vec2(w, 44.0), Sense::click());
        if resp.clicked() || resp.hovered() && self.blink.elapsed() > Duration::from_secs(2) {
            self.blink = Instant::now();
        }
        let blink = ease(ui.ctx(), self.blink, 0.1, 0.9);
        logo(ui.painter(), Rect::from_min_size(r.min + vec2(4.0, 3.0), vec2(38.0, 38.0)), blink);
        ui.painter().text(r.left_center() + vec2(52.0, 0.0), Align2::LEFT_CENTER, "RustMoments", FontId::new(17.0, semi()), TEXT);
        ui.add_space(16.0);
        ui.spacing_mut().item_spacing.y = 4.0;
        let pages = [
            (Page::Clips, ic::CLIPS, tr!("Klipler", "Clips")),
            (Page::Capture, ic::CAPTURE, tr!("Kayıt", "Recording")),
            (Page::Auto, ic::SMILE, tr!("Otomatik klip", "Auto clip")),
            (Page::Mic, ic::VOLUME, tr!("Ses", "Audio")),
            (Page::Games, ic::GAME, tr!("Oyunlar", "Games")),
            (Page::Share, ic::SHARE, tr!("Paylaşım", "Sharing")),
            (Page::General, ic::GEAR, tr!("Genel", "General")),
        ];
        // Seçim zemini sayfadan sayfaya kayar
        let top = ui.cursor().min;
        // Klipler'den sonra gelen "Ayarlar" başlığının yüksekliği
        let (h, head) = (42.0, 46.0);
        let now = pages.iter().position(|p| p.0 == self.page).unwrap_or(0) as f32;
        let y = follow(ui.ctx(), Id::new("nav-secim"), now * (h + 4.0) + if now > 0.0 { head + 4.0 } else { 0.0 }, 20.0);
        let sel = Rect::from_min_size(top + vec2(0.0, y), vec2(w, h));
        ui.painter().rect_filled(sel, 8, SIDE.lerp_to_gamma(BRAND, 0.26));
        ui.painter().rect_filled(Rect::from_min_size(sel.min + vec2(0.0, 9.0), vec2(4.0, h - 18.0)), 2, BRAND);
        for (n, (p, i, t)) in pages.into_iter().enumerate() {
            if n == 1 {
                let (r, _) = ui.allocate_exact_size(vec2(w, head), Sense::hover());
                ui.painter().hline(r.x_range().shrink(6.0), r.top() + 9.0, Stroke::new(1.0_f32, LINE));
                ui.painter().text(pos2(r.left() + 14.0, r.bottom() - 13.0), Align2::LEFT_CENTER, tr!("Ayarlar", "Settings"), FontId::new(12.5, semi()), DIM);
            }
            let on = self.page == p;
            let (r, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
            let resp = sure(resp);
            resp.widget_info(|| WidgetInfo::selected(WidgetType::SelectableLabel, true, on, t));
            let (s, v) = (hot(ui.ctx(), resp.id, on, 0.2), hot(ui.ctx(), resp.id.with("ust"), resp.hovered(), 0.14));
            ui.painter().rect_filled(r, 8, CARD_HI.gamma_multiply(v * (1.0 - s)));
            let text = DIM.lerp_to_gamma(TEXT, s.max(v));
            ui.painter().text(r.left_center() + vec2(28.0, 0.0), Align2::CENTER_CENTER, i, FontId::new(20.0, icons()), text.lerp_to_gamma(Color32::from_rgb(255, 107, 125), s));
            ui.painter().text(r.left_center() + vec2(52.0 + 2.0 * v * (1.0 - s), 0.0), Align2::LEFT_CENTER, t, FontId::new(14.5, semi()), text);
            if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() && !on {
                self.go(p);
            }
        }
        // Süs: panelin altında ortalı durur; tıklanınca gözünü kapatıp açar, başka bir şey yapmaz
        let k = 2.7;
        let o = pos2(all.center().x - 32.0 * k, all.bottom() - 30.0 - 47.0 * k);
        // Kısa pencerede menünün üstüne binmesin
        if o.y + 16.0 * k < ui.cursor().top() + 8.0 {
            return;
        }
        let to = ui.ctx().pointer_latest_pos().map_or(Vec2::ZERO, |m| (m - (o + vec2(33.0, 32.0) * k)) / 90.0).clamp(vec2(-4.0, -1.0), vec2(4.0, 1.0));
        let look = vec2(follow(ui.ctx(), Id::new("goz-x"), to.x, 9.0), follow(ui.ctx(), Id::new("goz-y"), to.y, 9.0));
        const WINK: f32 = 0.42;
        let turn = |w: Option<Instant>| w.map_or(1.0, |w| (w.elapsed().as_secs_f32() / WINK).min(1.0));
        let r = Rect::from_min_max(o + vec2(4.0, 16.0) * k, o + vec2(60.0, 50.0) * k);
        if ui.interact(r, Id::new("goz"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand).clicked() {
            // Açılırken yeniden basılırsa olduğu yerden kapanır, kapanırken basılırsa sürer
            let t = turn(self.wink);
            if t > 0.5 {
                self.wink = Some(Instant::now() - Duration::from_secs_f32((1.0 - t) * WINK));
            }
        }
        let wink = turn(self.wink);
        if wink < 1.0 {
            ui.ctx().request_repaint();
        }
        // İkisinden hangisi daha kapalıysa o
        let turn = if (wink - 0.5).abs() < (blink - 0.5).abs() { wink } else { blink };
        eye(ui.painter(), o, k, SIDE.lerp_to_gamma(BRAND, 0.5), SIDE, turn, look);
    }

    /// Klipler sayfasının üstündeki süzgeçler: hepsi, favoriler ve sığdığı kadar oyun; kalanı menüde
    pub fn filters(&mut self, ui: &mut Ui) {
        if !self.lib.loading && !self.lib.games.iter().any(|g| g.0 == self.filter) {
            self.filter.clear();
        }
        let (mut pick, mut best) = (None, false);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if chip(ui, tr!("Tümü", "All"), self.filter.is_empty() && !self.fav_only && !self.auto_only).clicked() {
                pick = Some((String::new(), 0));
            }
            if chip(ui, tr!("Favoriler", "Favorites"), self.fav_only).clicked() {
                pick = Some((String::new(), 1));
            }
            if self.auto_only || self.lib.clips.iter().any(|c| c.auto) {
                if chip(ui, tr!("Otomatik", "Auto"), self.auto_only).on_hover_text(tr!("Tepkilerinden kendiliğinden alınanlar", "Saved automatically from your reactions")).clicked() {
                    pick = Some((String::new(), 2));
                }
            }
            let mut end = ui.max_rect().right() - 20.0;
            if self.lib.clips.iter().any(|c| c.game != tr!("Montaj", "Montage")) {
                let n = self.week().len();
                let r = Rect::from_x_y_ranges(end - 260.0..=end + 12.0, ui.max_rect().top()..=ui.max_rect().top() + 32.0);
                let mut b = ui.new_child(UiBuilder::new().id_salt("hafta").max_rect(r).layout(Layout::right_to_left(Align::Center)));
                let tip = if self.filter.is_empty() { tr!("Son 7 günün en iyi kliplerini seçip tek videoda toplar; kaydetmeden önce izler, değiştirirsin", "Picks the best clips of the last 7 days and combines them into one video. You can watch and change it before saving").to_string() } else { trf!("{} için son 7 günün en iyi kliplerini tek videoda toplar", "Combines your best {} clips of the last 7 days into one video", self.filter) };
                best = button(&mut b, ic::STAR_ON, tr!("Haftanın en iyileri", "Best of the week"), None, n >= 2).on_hover_text(tip).on_disabled_hover_text(tr!("Son 7 günde en az iki klip olunca açılır", "Available when you have at least two clips from the last 7 days")).clicked();
                end = b.min_rect().left() - 12.0;
            }
            let mut rest = self.lib.games.iter().peekable();
            while let Some((g, _)) = rest.peek() {
                let w = ui.painter().layout_no_wrap(g.clone(), FontId::new(13.0, semi()), TEXT).size().x + 28.0;
                // Son oyun değilse "Diğer oyunlar" düğmesine yer kalmalı
                if ui.cursor().left() + w > end - 160.0 {
                    break;
                }
                if chip(ui, g, self.filter == *g).clicked() {
                    pick = Some((g.clone(), 0));
                }
                rest.next();
            }
            if rest.peek().is_some() {
                let rest: Vec<_> = rest.collect();
                let here = rest.iter().any(|g| g.0 == self.filter);
                let text = if here { self.filter.clone() } else { trf!("{} oyun daha", "{} more", rest.len()) };
                let mut text = text.chars().take(18).collect::<String>().trim_end().to_string();
                if here && text != self.filter {
                    text.push('…');
                }
                let r = chip(ui, &text, here);
                menu(Popup::menu(&r), 240.0, |ui| {
                    ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                        for (g, n) in rest {
                            if menu_item(ui, if self.filter == *g { ic::CHECK } else { "" }, &format!("{g}  ({n})"), None, true) {
                                pick = Some((g.clone(), 0));
                                ui.close();
                            }
                        }
                    });
                });
            }
        });
        if best {
            self.open_week();
        }
        if let Some((g, k)) = pick {
            let (fav, auto) = (k == 1, k == 2);
            if (&g, fav, auto) != (&self.filter, self.fav_only, self.auto_only) {
                (self.filter, self.fav_only, self.auto_only) = (g, fav, auto);
                new_scene(ui.ctx());
            }
        }
    }

    pub fn go(&mut self, p: Page) {
        self.page = p;
        new_scene(&self.ctx);
        self.procs.clear();
        self.mics.clear();
        self.speakers.clear();
        self.meters = Default::default();
        self.binding = None;
    }

    /// Yeni sürüm indiyse görünen şerit
    fn update_bar(&mut self, ui: &mut Ui) {
        let Some(v) = self.fresh.clone() else { return };
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width() - 8.0, 52.0), Sense::hover());
        ui.painter().rect(r, 14, CARD.lerp_to_gamma(ACCENT, 0.18), Stroke::new(1.0_f32, ACCENT.gamma_multiply(0.6)), StrokeKind::Inside);
        ui.painter().text(r.left_center() + vec2(18.0, 0.0), Align2::LEFT_CENTER, trf!("Yeni sürüm hazır: {v}", "New version ready: {v}"), FontId::new(14.0, semi()), TEXT);
        let mut b = ui.new_child(UiBuilder::new().id_salt("yeni-surum").max_rect(r.shrink2(vec2(14.0, 0.0))).layout(Layout::right_to_left(Align::Center)));
        if button(&mut b, ic::REFRESH, tr!("Yeniden başlat", "Restart"), Some(ACCENT), true).on_hover_text(tr!("Klipler ve ayarlar yerinde kalır; süren kayıt kesilmez", "Your clips and settings stay; a running recording is not interrupted")).clicked() {
            self.renew = true;
            ui.ctx().request_repaint();
        }
    }

    /// Klipler'in üstündeki şerit: kayıt durumu, klip ve kayıt düğmeleri
    pub fn status_bar(&mut self, ui: &mut Ui) {
        self.update_bar(ui);
        let s = self.status.clone();
        let on = matches!(s.state, State::Buffering | State::Recording);
        let rec = s.state == State::Recording;
        let (c, t) = if !self.alive {
            (RED, tr!("Kayıt kapalı", "Recording is off"))
        } else {
            match s.state {
                State::Idle => (DIM, tr!("Oyun bekleniyor", "Waiting for a game")),
                State::Buffering => (GREEN, tr!("Hazır", "Ready")),
                State::Recording => (RED, tr!("Kaydediliyor", "Recording")),
                State::Disabled => (DIM, tr!("Duraklatıldı", "Paused")),
            }
        };
        let screens = if self.alive && self.cfg.mode == crate::config::CaptureMode::Desktop { self.monitors(ui.ctx()) } else { None };
        let sub = if !self.alive {
            tr!("Arka plan servisi çalışmıyor", "The background service is not running").into()
        } else if !s.error.is_empty() {
            s.error.clone()
        } else if on {
            if rec { format!("{} · {}", crate::util::fmt_time(s.record_secs as f64), s.game) } else if let Some((all, at)) = &screens { format!("{} · {}", s.game, all[*at].label(*at)) } else { s.game.clone() }
        } else if s.state == State::Disabled {
            tr!("Yakalama kapalı", "Capture is off").into()
        } else {
            tr!("Otomatik başlar", "Starts automatically").to_string()
        };
        let w = ui.available_width();
        let (r, _) = ui.allocate_exact_size(vec2(w - 8.0, 58.0), Sense::hover());
        ui.painter().rect_filled(r, 14, CARD);
        let mut b = ui.new_child(UiBuilder::new().id_salt("durum-sag").max_rect(r.shrink2(vec2(14.0, 0.0))).layout(Layout::right_to_left(Align::Center)));
        if self.alive {
            toggle(&mut b, &mut self.cfg.enabled).on_hover_text(tr!("Oyunları yakala", "Capture games"));
            b.add_space(4.0);
            let rt = if rec { trf!("Kaydı durdur · {}", "Stop recording · {}", crate::util::fmt_time(s.record_secs as f64)) } else { tr!("Kaydı başlat", "Start recording").into() };
            if button(&mut b, ic::RECORD, &rt, rec.then_some(RED), s.state != State::Disabled).on_hover_text(trf!("Uzun kayıt ({})", "Long recording ({})", self.cfg.hotkey_record.label())).clicked() {
                ipc::send(Cmd::ToggleRecord);
            }
            let tip = if on { trf!("Son {} saniyeyi kaydeder", "Saves the last {} seconds", self.cfg.clip_seconds) } else { tr!("Bir oyun açılınca kullanılabilir", "Available when a game is open").into() };
            if button(&mut b, ic::SAVE, &trf!("Klip al · {}", "Save clip · {}", self.cfg.hotkey_clip.label()), Some(ACCENT), on).on_hover_text(tip).clicked() {
                ipc::send(Cmd::SaveClip);
            }
            if let Some((all, at)) = screens {
                b.add_space(4.0);
                self.monitor_map(&mut b, &all, at, vec2(120.0, 54.0), !rec);
            }
        } else if button(&mut b, "", tr!("Kaydı aç", "Turn on"), Some(ACCENT), true).clicked() {
            if let Err(e) = spawn_self(&["--daemon"]) {
                self.note(e.to_string(), true);
            }
            self.alive_at = Instant::now() - Duration::from_secs(1);
        }
        let r = r.with_max_x(b.min_rect().left() - 10.0);
        let dot = r.left_center() + vec2(20.0, 0.0);
        // Yakalarken nokta yavaşça nabız atar; pencere arkadayken durur
        if on && motion() && ui.input(|i| i.focused) {
            let k = (ui.input(|i| i.time) / 1.6).fract() as f32;
            ui.painter().circle_filled(dot, 5.0 + 8.0 * k, c.gamma_multiply(0.35 * (1.0 - k)));
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }
        ui.painter().circle_filled(dot, 5.0, c);
        let p = ui.painter().with_clip_rect(Rect::from_min_max(r.min, r.max - vec2(6.0, 0.0)));
        p.text(r.left_top() + vec2(36.0, 20.0), Align2::LEFT_CENTER, t, FontId::new(13.5, semi()), TEXT);
        p.text(r.left_top() + vec2(36.0, 39.0), Align2::LEFT_CENTER, &sub, FontId::proportional(12.0), if s.error.is_empty() { DIM } else { ORANGE });
        let info = if on { trf!("{sub}\n{}x{} · {:.0} fps · son {} sn hazır\n{} · atlanan kare: {}", "{sub}\n{}x{} · {:.0} fps · last {} sec ready\n{} · skipped frames: {}", s.width, s.height, s.fps, s.buffer_secs, s.encoder, s.dropped) } else { sub };
        ui.interact(r, ui.id().with("durum"), Sense::hover()).on_hover_text(info);
    }

    fn overlays(&mut self, ctx: &Context) {
        // Kapanan pencerenin izi küçülerek kaybolur
        if let Some((r, at)) = self.ghost {
            let t = ease(ctx, at, 0.0, 0.16);
            if t < 1.0 {
                let p = ctx.layer_painter(LayerId::new(Order::Foreground, Id::new("kapanan")));
                p.rect_filled(ctx.content_rect(), 0, Color32::from_black_alpha((100.0 * (1.0 - t)) as u8));
                p.rect_filled(r.shrink(14.0 * t).translate(vec2(0.0, 12.0 * t)), 16, SIDE.gamma_multiply(1.0 - t));
            } else {
                self.ghost = None;
            }
        }
        if self.notes.is_empty() && self.job.is_none() {
            return;
        }
        const OUT: Duration = Duration::from_millis(220);
        Area::new(Id::new("bildirim")).order(Order::Foreground).anchor(Align2::RIGHT_BOTTOM, vec2(-20.0, -20.0)).show(ctx, |ui| {
            ui.set_width(340.0);
            for n in &self.notes {
                let gone = n.until - OUT;
                let out = if Instant::now() < gone {
                    ctx.request_repaint_after(gone - Instant::now());
                    0.0
                } else {
                    ease(ctx, gone, 0.0, OUT.as_secs_f32())
                };
                let t = ease(ctx, n.born, 0.0, 0.32) * (1.0 - out);
                let c = if n.err { RED } else { GREEN };
                faded(ui, t, vec2(60.0 * (1.0 - t), 0.0), |ui| {
                    float(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
                            // Simge yaylanarak büyür
                            let k = ease(ui.ctx(), n.born, 0.12, 0.35);
                            ui.painter().circle_filled(r.center(), 13.0 * (k + 0.35 * (k * std::f32::consts::PI).sin()), c.gamma_multiply(0.22));
                            ui.painter().text(r.center(), Align2::CENTER_CENTER, if n.err { ic::WARN } else { ic::CHECK }, FontId::new(13.0, icons()), c);
                            ui.add(Label::new(&n.text).wrap());
                        });
                    });
                });
            }
            if let Some(j) = &self.job {
                float(ui, |ui| {
                    let f = j.pr.permille.load(Ordering::Relaxed) as f32 / 1000.0;
                    ui.horizontal(|ui| {
                        ui.label(strong(&j.label, 13.5));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if icon_button(ui, ic::CLOSE, tr!("İptal", "Cancel"), true).clicked() {
                                j.pr.cancel.store(true, Ordering::Relaxed);
                            }
                            ui.label(dim(trf!("%{:.0}", "{:.0}%", f * 100.0)));
                        });
                    });
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
                    ui.painter().rect_filled(r, 3, INPUT);
                    let w = follow(ui.ctx(), Id::new("ilerleme"), r.width() * f, 10.0);
                    let bar = Rect::from_min_size(r.min, vec2(w, 6.0));
                    ui.painter().rect_filled(bar, 3, ACCENT);
                    if motion() {
                        // Dolan kısımda gezinen parlaklık
                        let k = (ui.input(|i| i.time) / 1.3).fract() as f32;
                        let x = bar.left() + (bar.width() + 60.0) * k - 60.0;
                        ui.painter().with_clip_rect(bar).rect_filled(Rect::from_min_size(pos2(x, bar.top()), vec2(60.0, 6.0)), 3, Color32::from_white_alpha(60));
                        ui.ctx().request_repaint_after(Duration::from_millis(33));
                    }
                });
            }
        });
    }
}

/// Köşede yüzen kutu
fn float(ui: &mut Ui, f: impl FnOnce(&mut Ui)) {
    Frame::NONE
        .fill(SIDE)
        .stroke(Stroke::new(1.0_f32, LINE))
        .shadow(epaint::Shadow { offset: [0, 6], blur: 20, spread: 0, color: Color32::from_black_alpha(90) })
        .corner_radius(12)
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(312.0);
            f(ui)
        });
}

pub fn share_dir() -> PathBuf {
    let d = crate::util::cache_dir().join("paylas");
    let _ = std::fs::create_dir_all(&d);
    d
}
