use super::*;
use std::{cell::RefCell, sync::mpsc};

use crate::workflow::refs::GalleryPreview;

type Preview = (String, Result<GalleryPreview>);

#[derive(Default)]
pub(in crate::workflow::tui) struct Gallery {
    pub(in crate::workflow::tui) catalog: RefCell<Option<Value>>,
    pub(in crate::workflow::tui) picks: Vec<(String, String)>,
    pub(in crate::workflow::tui) native: bool,
    pub(in crate::workflow::tui) fullscreen: bool,
    preview: Option<Preview>,
    pending: Option<mpsc::Receiver<Preview>>,
}

impl Page {
    pub(in crate::workflow::tui) fn preview_id(&self) -> Option<&str> {
        match self.items.get(self.selected)?.action.as_ref()? {
            Action::Open(Route::GalleryUse(id)) => Some(id),
            _ => None,
        }
    }
}

impl Gallery {
    pub(in crate::workflow::tui) fn refresh(&mut self) {
        self.catalog.get_mut().take();
        self.preview = None;
    }

    pub(in crate::workflow::tui) fn preview(&self, id: &str) -> Option<&Result<GalleryPreview>> {
        self.preview
            .as_ref()
            .filter(|(key, _)| key == id)
            .map(|(_, image)| image)
    }
}

impl App {
    // Only one preview transfer can be in flight. Skip intermediate cursor positions.
    pub(in crate::workflow::tui) fn poll_gallery(&mut self) -> bool {
        let mut ready = false;
        if let Some(pending) = &self.gallery.pending {
            match pending.try_recv() {
                Ok(result) => {
                    self.gallery.preview = Some(result);
                    self.gallery.pending = None;
                    ready = true;
                }
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => self.gallery.pending = None,
            }
        }
        let Some(id) = self.current().preview_id() else {
            self.gallery.fullscreen = false;
            return false;
        };
        if self.gallery.preview(id).is_some() {
            return ready;
        }
        let id = id.to_owned();
        let (send, receive) = mpsc::channel();
        self.gallery.pending = Some(receive);
        let root = self.root.clone();
        let native = self.gallery.native;
        std::thread::spawn(move || {
            let result = crate::workflow::refs::gallery_preview(&root, &id, native);
            let _ = send.send((id, result));
        });
        false
    }

    pub(super) fn gallery_page(&self, filters: &[String]) -> Result<Page> {
        let mut cache = self.gallery.catalog.borrow_mut();
        if cache.is_none() {
            match self.query(&["refs", "gallery"]) {
                Ok(value) => *cache = Some(value),
                Err(error) => {
                    return Ok(Page::new(
                        "Galeri tidak tersedia",
                        error,
                        vec![
                            item(
                                "Coba lagi",
                                "Periksa koneksi ke R2. Untuk membuka sampel tanpa koneksi, jalankan BINER_GALLERY_URL='' biner.",
                                Action::Refresh,
                            ),
                            local_library(),
                        ],
                    ));
                }
            }
        }
        let catalog = cache.as_ref().unwrap();
        let filter = |key: &str| {
            filters
                .iter()
                .filter_map(|arg| arg.split_once('='))
                .find(|(flag, _)| *flag == key)
                .map_or("", |(_, value)| value)
        };
        let search = filter("--search").to_lowercase();
        let category = filter("--category");
        let mut items = Vec::new();
        for row in entries(catalog, "entries") {
            let kind = str_at(row, "category");
            let id = format!("{}@{}", str_at(row, "id"), row["version"]);
            let title = str_at(row, "title");
            if (!category.is_empty() && kind != category)
                || (!search.is_empty()
                    && ![title, &id, kind, display_label(kind)]
                        .iter()
                        .any(|s| s.to_lowercase().contains(&search)))
            {
                continue;
            }
            let selected = self
                .gallery
                .picks
                .iter()
                .filter(|(_, key)| key == &id)
                .map(|(s, _)| display_label(s))
                .collect::<Vec<_>>();
            let label = if selected.is_empty() {
                title.to_string()
            } else {
                format!("✓ {title}")
            };
            let detail = format!(
                "{} · {id}\n{}",
                display_label(kind),
                if selected.is_empty() {
                    "Enter: tentukan kegunaan gambar.".into()
                } else {
                    format!(
                        "Dipilih untuk {}. Enter untuk mengubah.",
                        selected.join(", ")
                    )
                }
            );
            items.push(item(label, detail, go(Route::GalleryUse(id))));
        }
        let count = items.len();
        let chosen = self.gallery.picks.len();
        if chosen > 0 {
            items.push(
                item(
                    format!("Tinjau pilihan ({chosen})"),
                    "Periksa gambar dan kegunaannya sebelum menyimpan ke proyek.",
                    go(Route::GalleryReview),
                )
                .key('s'),
            );
        }
        items.push(item("Cari dan saring", "Cari judul atau pilih kategori. Pilihan sebelumnya tetap tersimpan selama sesi ini.", Action::Form(Form::new("Cari gambar", "Kosongkan kedua isian untuk melihat semua gambar.", vec![
            field("Pencarian", "--search", filter("--search")).optional(),
            choice("Kategori", "--category", category, VISUAL_CHOICES).optional(),
        ], FormTarget::GalleryFilter))).key('/'));
        if !filters.is_empty() {
            items.push(item(
                "Hapus filter",
                "Lihat seluruh galeri.",
                go(Route::Gallery(vec![])),
            ));
        }
        items.push(local_library());
        let source = if catalog["source"] == "r2" {
            "R2"
        } else {
            "bawaan"
        };
        Ok(Page::new(
            format!("Galeri {source} · {count} gambar · {chosen} dipilih"),
            if count == 0 {
                "Tidak ada gambar yang cocok. Ubah atau hapus filter."
            } else {
                "Enter memilih kegunaan. S untuk meninjau dan menyimpan."
            },
            items,
        ))
    }

    fn visual_sprint(&self) -> Option<&str> {
        (self.state["project_state"] == "active" && self.state["phase"] == "references")
            .then(|| self.state["sprint_id"].as_str())
            .flatten()
    }

    pub(super) fn gallery_use(&self, id: &str) -> Page {
        let sprint = self.visual_sprint();
        let mut items = vec![];
        for &surface in SURFACES {
            if sprint.is_some() && !entries(&self.state, "surfaces").any(|s| s == surface) {
                continue;
            }
            let pair = (surface.to_owned(), id.to_owned());
            let checked = self.gallery.picks.contains(&pair);
            items.push(item(format!("[{}] {}", if checked { "x" } else { " " }, display_label(surface)), if checked { "Hapus kegunaan ini dari pilihan." } else { "Tambahkan ke pilihan lalu kembali ke galeri. Gambar pertama per bagian menjadi acuan utama." }, Action::Pick(pair)));
        }
        if let Some(sprint) = sprint {
            items.push(self.scope_item(sprint));
        }
        Page::new(
            "Gunakan gambar untuk apa?",
            format!("{id}\nPilih lagi gambar yang sama untuk menambah kegunaan lain."),
            items,
        )
    }

    pub(super) fn gallery_review(&self) -> Result<Page> {
        let mut cmd = Invocation::write(&["refs", "collect"]);
        if let Some(id) = self.visual_sprint() {
            cmd.args.extend(["--sprint".into(), id.into()]);
        }
        let mut body = String::new();
        let existing = self.query(&["refs", "list"])?;
        let mut replace = false;
        for &surface in SURFACES {
            let mut matches = self
                .gallery
                .picks
                .iter()
                .filter(|(s, _)| s == surface)
                .peekable();
            if matches.peek().is_none() {
                continue;
            }
            body.push_str(&format!("{}\n", display_label(surface)));
            for (i, (_, id)) in matches.enumerate() {
                let role = if i == 0 { "Utama" } else { "Tambahan" };
                body.push_str(&format!("  {role}: {id}\n"));
                cmd.args
                    .extend(["--pick".into(), format!("{surface}={id}")]);
            }
            for pin in entries(&existing, "pins").filter(|pin| pin["surface"] == surface) {
                replace = true;
                body.push_str(&format!(
                    "  Akan diganti: {}@{}\n",
                    str_at(pin, "id"),
                    pin["version"]
                ));
            }
        }
        if body.is_empty() {
            return Err("Belum ada pilihan. Kembali ke galeri.".into());
        }
        let label = if replace {
            cmd.args.push("--replace".into());
            "Ganti referensi dan simpan"
        } else {
            "Simpan referensi"
        };
        let mut items = vec![item(
            label,
            "Unduh dan verifikasi gambar pilihan. Simpan di proyek dan kunci versinya.",
            Action::Run(cmd),
        )];
        items.extend(self.gallery.picks.iter().map(|(surface, id)| {
            item(
                format!("Hapus {} · {id}", display_label(surface)),
                "Batalkan pilihan ini tanpa mengubah berkas proyek.",
                Action::Pick((surface.clone(), id.clone())),
            )
        }));
        Ok(Page::new("Tinjau pilihan gambar", body, items))
    }

    pub(super) fn scope_item(&self, id: &str) -> Item {
        let current = entries(&self.state, "surfaces")
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        item(
            "Ubah bagian visual",
            "Tandai satu atau beberapa bagian. Kosongkan jika sprint tidak membutuhkan desain.",
            go(Route::Scope(id.into(), current)),
        )
    }

    pub(super) fn scope_page(&self, id: &str, selected: &[String]) -> Result<Page> {
        if self.state["sprint_id"] != id || self.state["project_state"] != "active" {
            return Err("Buka sprint aktif terlebih dahulu.".into());
        }
        let mut cmd = Invocation::write(&["sprint", "surfaces", id]);
        let mut items = vec![];
        for &surface in SURFACES {
            let checked = selected.iter().any(|s| s == surface);
            if checked {
                cmd.args.extend(["--surface".into(), surface.into()]);
            }
            items.push(
                item(
                    format!(
                        "[{}] {}",
                        if checked { "x" } else { " " },
                        display_label(surface)
                    ),
                    "Enter untuk menandai atau menghapus tanda. Tekan S untuk meninjau.",
                    Action::ToggleSurface(surface),
                )
                .key(' '),
            );
        }
        let label = if selected.is_empty() {
            cmd.args.push("--none".into());
            "Tanpa desain · lanjut ke pengerjaan"
        } else {
            "Simpan bagian visual"
        };
        items.push(
            item(
                label,
                "Tinjau cakupan sprint sebelum mengonfirmasi.",
                Action::Run(cmd),
            )
            .key('s'),
        );
        Ok(Page::new(
            "Apa yang ingin kamu desain?",
            "Pilih semua bagian yang akan didesain. Referensi gambar opsional.",
            items,
        ))
    }

    pub(super) fn direction_items(&self, id: &str) -> Vec<Item> {
        let scope = entries(&self.state, "surfaces")
            .filter_map(Value::as_str)
            .map(display_label)
            .collect::<Vec<_>>()
            .join(", ");
        let mut items = Vec::new();
        if entries(&self.state, "required_files").any(|path| path == "docs/design/REFERENCES.json")
        {
            items.push(item(
                "Lanjut ke desain",
                format!("Gunakan referensi yang sudah dikunci untuk {scope}."),
                write(&["sprint", "advance", id, "--design-source", "references"]),
            ));
        }
        let mut detail = format!(
            "{scope}. Pilih gambar dari galeri R2, tentukan kegunaannya, lalu tekan S untuk menyimpan."
        );
        if let Some(error) = self.state["reference_error"].as_str() {
            detail.push_str(&format!("\nReferensi lama tidak tersedia. Pilih pengganti atau arah lain.\nDetail teknis: {error}"));
        }
        items.extend([
            item("Gunakan referensi", detail, go(Route::Gallery(vec![]))).key('g'),
            item("Desain dari nol", format!("Buat arah visual untuk {scope} dari brief tanpa gambar acuan. Persetujuan desain tetap diperlukan."), write(&["sprint", "advance", id, "--design-source", "scratch"])),
            item("Gunakan desain yang sudah ada", "Lanjutkan desain di file Figma yang kamu pilih, tanpa harus memilih gambar.", Form::command("Gunakan desain yang sudah ada", "Tempel tautan file desain Figma yang akan dilanjutkan. Biner tidak membuka atau menyetujui file ini.", vec![field("Tautan Figma", "--figma", "")], Invocation::write(&["sprint", "advance", id, "--design-source", "existing"]))),
            self.scope_item(id),
        ]);
        items
    }
}

fn local_library() -> Item {
    item(
        "Lanjutan · Pustaka lokal",
        "Impor gambar lokal, periksa versi, atau atur penyimpanan privat.",
        go(Route::References(vec![])),
    )
    .key('l')
}
