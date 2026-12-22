use super::*;
use std::{collections::BTreeMap, fmt::Write as _};

const RULE_TASKS: &[&str] = &[
    "",
    "discovery",
    "setup",
    "planning",
    "figma-design",
    "figma-audit",
    "ui",
    "logic",
    "export",
    "bug-fix",
    "qa",
    "release",
];
const RULE_PLATFORMS: &[&str] = &["", "web", "ios", "mixed"];

impl App {
    pub(super) fn rules(&self, filters: &[String]) -> Result<Page> {
        let mut args = vec!["rules", "list"];
        args.extend(filters.iter().map(String::as_str));
        let value = self.query(&args)?;
        let rules = value["rules"].as_array().map_or(&[][..], Vec::as_slice);
        let mut items = Vec::with_capacity(rules.len() + 5);
        let resolution = if !rules.is_empty() {
            self.query(&["rules", "resolve"])
        } else {
            Ok(Value::Null)
        };
        let mut decisions = BTreeMap::new();
        if let Ok(resolved) = &resolution {
            for (key, status) in [("read_by_omp", "Berlaku"), ("skipped", "Dilewati")] {
                for rule in entries(resolved, key) {
                    decisions.insert(str_at(rule, "id"), (status, str_at(rule, "reason")));
                }
            }
        }
        for rule in rules {
            let id = str_at(rule, "id");
            let enabled = rule["enabled"] == true;
            let applicability = match decisions.get(id) {
                Some((status, reason)) => format!("{status}\nDetail teknis: {reason}"),
                None => {
                    "Pratinjau penentuan aturan untuk melihat apakah aturan ini berlaku.".into()
                }
            };
            items.push(item(
                format!(
                    "{:<9}  {} / {}",
                    rule_switch(rule),
                    str_at(rule, "category"),
                    str_at(rule, "name")
                ),
                format!(
                    "{applicability}\n{}\n{}",
                    rule_scope(rule),
                    str_at(rule, "path")
                ),
                go(Route::Rule(id.into(), enabled)),
            ));
        }
        let count = items.len();
        let mut filter = item(
            "Cari dan saring aturan",
            "Saring menurut teks, kategori, jenis tugas, atau platform. Kosongkan isian untuk melihat semua aturan.",
            Action::Form(Form::new(
                "Saring aturan",
                "Hanya daftar ini yang berubah. Cakupan aturan tetap mengikuti tugas saat ini.",
                vec![
                    field("Teks pencarian", "--search", filter_value(filters, "--search")).optional(),
                    field(
                        "Kategori",
                        "--category",
                        filter_value(filters, "--category"),
                    )
                    .optional(),
                    choice(
                        "Jenis tugas",
                        "--task",
                        filter_value(filters, "--task"),
                        RULE_TASKS,
                    )
                    .optional(),
                    choice(
                        "Platform",
                        "--platform",
                        filter_value(filters, "--platform"),
                        RULE_PLATFORMS,
                    )
                    .optional(),
                ],
                FormTarget::RulesFilter,
            )),
        )
        .key('/');
        filter.aliases = "rules";
        items.push(filter);
        items.extend([
            item("Tambah aturan", "Buat aturan dari berkas Markdown dan tentukan cakupannya. ID aturan yang sudah ada tidak ditimpa.", Form::command("Buat aturan proyek", "Isi ID yang tetap dan jalur berkas Markdown, misalnya docs/aturan.md. Isi all hanya jika aturan berlaku untuk semua jenis tugas.", vec![
                field("ID aturan", "", ""), field("Nama", "--name", ""), field("Kategori", "--category", "General"),
                field("Jenis tugas atau all", "--task", "all"), field("Jenis tugas tambahan", "--task", "").optional(),
                choice("Platform", "--platform", "all", &["all", "web", "ios", "mixed"]), field("Berkas Markdown aturan", "--file", ""),
            ], Invocation::write(&["rules", "new"]))).key('a'),
            item("Simpan preset aturan", "Simpan salinan isi, cakupan, dan status aktif aturan saat ini.", Form::command("Simpan preset aturan", "Preset yang sudah ada tidak ditimpa. Gunakan nama baru untuk salinan lain.", vec![field("Nama preset", "", "")], Invocation::write(&["rules", "preset", "save"]))).key('s'),
            item("Lihat preset aturan", "Baca salinan aturan atau pratinjau perubahan sebelum menerapkannya.", go(Route::Presets)),
            item("Pratinjau penentuan aturan", "Lihat aturan yang perlu dibaca atau dilewati OMP untuk tugas saat ini atau pilihan simulasi.", Form::command("Simulasikan penentuan aturan", "Kosongkan isian untuk memakai konteks saat ini. Sprint tidak berubah.", vec![
                choice("Jenis tugas", "--task", "", RULE_TASKS).optional(), choice("Platform", "--platform", "", RULE_PLATFORMS).optional(),
                field("Kemampuan", "--capability", "").optional(),
            ], Invocation::read(&["rules", "resolve"]).result(ResultView::Prompt))),
        ]);
        let mut body = if count == 0 {
            "Tidak ada aturan yang cocok. Kosongkan filter atau tambahkan aturan proyek.".into()
        } else {
            format!("{count} aturan menurut kategori · Buka aturan untuk membaca Markdown.")
        };
        body.push_str(&filter_summary(
            filters,
            &[
                ("Pencarian", "--search"),
                ("Kategori", "--category"),
                ("Jenis tugas", "--task"),
                ("Platform", "--platform"),
            ],
        ));
        if let Err(error) = resolution {
            let _ = write!(
                body,
                "\n\nBelum dapat menentukan aturan yang berlaku. Pratinjau penentuan aturan untuk mencoba lagi.\nDetail teknis: {error}"
            );
        }
        Ok(Page::new("Pustaka aturan", body, items))
    }

    pub(super) fn rule(&self, id: &str, previous_enabled: bool) -> Result<Page> {
        let value = self.query(&["rules", "preview", id])?;
        let enabled = value["enabled"].as_bool().unwrap_or(previous_enabled);
        let name = value["name"].as_str().unwrap_or(id);
        let markdown = str_at(&value, "markdown");
        let applicability = if value["matches"] == true {
            "Berlaku untuk tugas saat ini · Belum menjadi bukti bahwa aturan telah dibaca".into()
        } else {
            format!(
                "Dilewati untuk tugas saat ini\nDetail teknis: {}",
                str_at(&value, "reason")
            )
        };
        let body = format!(
            "{} · {applicability}\n{}\n{}\n\n{markdown}",
            rule_switch(&value),
            rule_scope(&value),
            str_at(&value, "path")
        );
        let mut items = vec![
            item("Edit draf aturan", "Simpan draf lalu keluar dari editor untuk mengirim perubahan. Perubahan yang belum disimpan tidak diterapkan. Jika draf ditolak, Biner menyimpannya dan menampilkan jalurnya.", Action::Run(Invocation::write(&["rules", "edit", id]).external(External::Editor))).key('e'),
        ];
        if value["mandatory"] == true {
            items.push(Item::disabled(
                "Nonaktifkan aturan",
                "Aturan wajib proyek tidak bisa dinonaktifkan.",
            ));
        } else {
            items.insert(
                0,
                item(
                    if enabled {
                        "Nonaktifkan aturan"
                    } else {
                        "Aktifkan aturan"
                    },
                    "Ubah status aturan hanya untuk proyek ini. Cakupan jenis tugas dan platform tetap sama.",
                    write(&["rules", if enabled { "disable" } else { "enable" }, id]),
                )
                .key(' '),
            );
        }
        if value["mandatory"] != true {
            items.push(item(
                "Hapus aturan ini…",
                "Ketik ID aturan persis seperti yang ditampilkan. Esc membatalkan tanpa menghapus aturan.",
                Action::Form(Form::new(
                    "Konfirmasi penghapusan aturan",
                    format!("Ketik {id} persis seperti yang ditampilkan untuk menghapus aturan ini dari proyek."),
                    vec![field("ID aturan", "", "")],
                    FormTarget::ConfirmExact {
                        id: id.into(),
                        invocation: Invocation::write(&["rules", "delete", id, "--confirm"]),
                    },
                )),
            ));
        }
        let mut page = Page::new(format!("Aturan · {name}"), body, items);
        page.copy = Some(markdown.into());
        page.compact_details = true;
        page.json = Some(value);
        Ok(page)
    }

    pub(super) fn presets(&self) -> Result<Page> {
        let value = self.query(&["rules", "preset", "list"])?;
        let mut items = Vec::new();
        for entry in entries(&value, "presets") {
            let Some(name) = entry["name"].as_str() else {
                continue;
            };
            items.extend([
                item(
                    format!("{name} · Lihat isi preset"),
                    format!("{} aturan tersimpan, termasuk Markdown, cakupan, dan status aktif. Membuka preset pribadi ini tidak mengubah aturan proyek.", entry["rule_count"]),
                    read(&["rules", "preset", "inspect", name]),
                ),
                item(
                    format!("{name} · Pratinjau perubahan proyek"),
                    "Tinjau penambahan, pembaruan, dan konflik sebelum menerapkan. Aturan yang tidak ada di preset tidak dihapus.",
                    Action::Run(
                        Invocation::read(&["rules", "preset", "apply", name]).result(
                            ResultView::Confirm {
                                flag: "--execute",
                                digest: Some(("approval_digest", "--approve")),
                            },
                        ),
                    ),
                ),
                item(
                    format!("{name} · Hapus preset…"),
                    "Ketik nama preset persis seperti yang ditampilkan. Aturan proyek tidak dihapus.",
                    Action::Form(Form::new(
                        "Konfirmasi penghapusan preset",
                        format!("Ketik {name} persis seperti yang ditampilkan untuk menghapus preset ini."),
                        vec![field("Nama preset", "", "")],
                        FormTarget::ConfirmExact {
                            id: name.into(),
                            invocation: Invocation::write(&[
                                "rules",
                                "preset",
                                "delete",
                                name,
                                "--confirm",
                            ]),
                        },
                    )),
                ),
            ]);
        }
        Ok(Page::new(
            "Preset aturan",
            if items.is_empty() {
                "Belum ada preset. Kembali ke Pustaka aturan dan tekan S untuk menyimpan preset."
            } else {
                "Lihat isi preset pribadi atau bandingkan dengan aturan proyek. Keduanya tidak mengubah berkas."
            },
            items,
        ))
    }

    pub(super) fn omp(&self) -> Page {
        let rules = self.query(&["rules", "resolve"]);
        let failed = rules.is_err();
        let blocked = self.state["blocked"] == true;
        let authorized = !blocked && self.state["implementation_authorized"] == true;
        let mut body = String::from(if blocked {
            "Terhambat · Selesaikan hambatan sebelum mengikuti rencana baca."
        } else if authorized {
            "Siap dikerjakan · Ikuti cakupan yang diizinkan di rincian tugas saat ini."
        } else {
            "Hanya konteks · Pengerjaan tugas belum diizinkan."
        });
        for (key, label) in [("blockers", "Hambatan"), ("evidence_gaps", "Bukti kurang")] {
            for reason in entries(&self.state, key).filter_map(Value::as_str) {
                let _ = write!(body, "\n{label}: {reason}");
            }
        }
        body.push_str("\nTab menampilkan tindakan. C menyalin rencana baca jika tersedia. Di pratinjau instruksi, C menyalin instruksi. Menyalin tidak menjalankan OMP.");
        let value = match rules {
            Ok(value) => {
                body.push_str(
                    "\n\nUrutan baca yang disarankan · Bukan bukti bahwa berkas sudah dibaca.",
                );
                append_paths(
                    &mut body,
                    "1. Instruksi awal, spesifikasi, dan rincian tugas",
                    &value,
                    "entry_files",
                );
                append_paths(
                    &mut body,
                    "2. Berkas referensi yang berlaku",
                    &value,
                    "reference_files",
                );
                for (key, label) in [
                    ("read_by_omp", "3. Aturan yang berlaku"),
                    ("skipped", "Aturan yang dilewati"),
                ] {
                    let _ = write!(body, "\n\n{label} ({})", entries(&value, key).count());
                    for row in entries(&value, key) {
                        let _ = write!(
                            body,
                            "\n- {}\n  Detail teknis: {}\n  {}",
                            str_at(row, "name"),
                            str_at(row, "reason"),
                            str_at(row, "path")
                        );
                    }
                }
                value
            }
            Err(error) => {
                let _ = write!(
                    body,
                    "\n\nGagal: Rencana baca belum tersedia. Periksa berkas proyek, lalu pilih Coba lagi penentuan aturan.\nDetail teknis: {error}"
                );
                append_paths(
                    &mut body,
                    "Berkas yang tercatat di proyek",
                    &self.state,
                    "required_files",
                );
                Value::Null
            }
        };
        let implementation = item(
            if authorized {
                "Siapkan instruksi untuk OMP"
            } else {
                "Periksa instruksi untuk OMP"
            },
            "Buka pratinjau dari konteks saat ini. Biner melaporkan izin atau berkas yang masih kurang; OMP tidak dijalankan.",
            prompt(&["prompts", "implementation"]),
        );
        let files = item(
            "Periksa berkas proyek",
            "Buka spesifikasi dan rincian tugas dari jalur yang tercatat.",
            go(Route::Files),
        );
        let has_reading_plan = value["text"].is_string();
        let mut items = Vec::new();
        if !has_reading_plan {
            items.push(item(
                "Coba lagi penentuan aturan",
                "Muat ulang konteks OMP tanpa mengubah tahap alur.",
                Action::Refresh,
            ));
        }
        if authorized && has_reading_plan {
            items.extend([implementation, files]);
        } else {
            items.extend([files, implementation]);
        }
        items.push(item(
            "Siapkan instruksi Figma",
            "Buka pratinjau instruksi untuk OMP berdasarkan cakupan Figma dan masukan yang disetujui. OMP dan Figma tidak dijalankan.",
            prompt(&["design", "brief"]),
        ));
        if has_reading_plan {
            let mut copy = item(
                "Salin rencana baca",
                "Salin keluaran asli penentuan aturan, bukan bukti bahwa berkas telah dibaca.",
                Action::Copy,
            )
            .key('c');
            copy.aliases = "proposed reading plan";
            items.extend([
                item(
                    "Baca rencana baca lengkap",
                    "Buka keluaran asli penentuan aturan, termasuk instruksi untuk tugas ini.",
                    prompt(&["rules", "resolve"]),
                ),
                copy,
            ]);
        }
        if entries(&self.state, "required_files")
            .any(|file| file.as_str() == Some("docs/design/REFERENCES.json"))
        {
            let surfaces = entries(&self.state, "surfaces")
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>();
            match crate::workflow::refs::pinned(&self.root, &surfaces) {
                Ok(pins) => {
                    let mut invocation =
                        Invocation::read(&["refs", "preview", "--open"]).external(External::Viewer);
                    for pin in pins.as_array().into_iter().flatten() {
                        if let (Some(id), Some(version)) =
                            (pin["id"].as_str(), pin["version"].as_u64())
                        {
                            invocation.args.push(format!("{id}@{version}"));
                        }
                    }
                    if invocation.args.len() > 3 {
                        items.push(item("Pratinjau versi referensi yang dikunci", "Buka hanya versi yang dikunci untuk tugas ini, bukan pilihan lain di pustaka.", Action::Run(invocation)).key('p'));
                    }
                }
                Err(error) => items.push(Item::disabled(
                    "Pratinjau versi referensi yang dikunci",
                    format!(
                        "Periksa berkas referensi proyek, lalu muat ulang.\nDetail teknis: {error}"
                    ),
                )),
            }
        }
        items.push(
            item(
                "Tampilkan konteks JSON",
                "Lihat respons asli penentuan langkah berikutnya dan aturan.",
                Action::Json,
            )
            .key('j'),
        );
        let mut page = Page::new("Konteks OMP", body, items);
        page.failed = failed;
        page.copy = value["text"].as_str().map(str::to_owned);
        page.json = Some(serde_json::json!({ "schema": 1, "next": self.state, "rules": value }));
        page.compact_details = true;
        page
    }

    pub(super) fn references(&self, filters: &[String]) -> Result<Page> {
        let mut args = vec!["refs", "list"];
        args.extend(filters.iter().map(String::as_str));
        let value = self.query(&args)?;
        let storage = str_at(&value, "storage");
        let prefix = str_at(&value, "prefix");
        let mut by_version = BTreeMap::new();
        let mut by_surface = BTreeMap::new();
        for (key, pinned) in [("selections", false), ("pins", true)] {
            for row in entries(&value, key) {
                by_version
                    .entry(reference_key(row))
                    .or_insert_with(Vec::new)
                    .push((pinned, row));
                by_surface
                    .entry(str_at(row, "surface"))
                    .or_insert_with(Vec::new)
                    .push((pinned, row));
            }
        }
        let mut surfaces = String::new();
        for (surface, choices) in &by_surface {
            let _ = write!(surfaces, "\n\n{surface}");
            for &(pinned, row) in choices {
                let _ = write!(surfaces, "\n{}", reference_choice(pinned, row, true));
            }
        }
        let mut filter = item(
            "Cari dan saring referensi",
            "Saring menurut teks, koleksi, kategori, tag, atau area desain.",
            Action::Form(Form::new(
                "Saring referensi",
                "Hanya hasil pencarian yang berubah. Kosongkan isian untuk melihat seluruh pustaka.",
                vec![
                    field("Teks pencarian", "--search", filter_value(filters, "--search")).optional(),
                    field(
                        "Koleksi",
                        "--collection",
                        filter_value(filters, "--collection"),
                    )
                    .optional(),
                    field(
                        "Kategori",
                        "--category",
                        filter_value(filters, "--category"),
                    )
                    .optional(),
                    field("Tag", "--tag", filter_value(filters, "--tag")).optional(),
                    field(
                        "ID area desain",
                        "--surface",
                        filter_value(filters, "--surface"),
                    )
                    .optional(),
                ],
                FormTarget::ReferenceFilter,
            )),
        )
        .key('/');
        filter.aliases = "refs references";
        let mut references = entries(&value, "references").collect::<Vec<_>>();
        references.sort_unstable_by_key(|&row| {
            (
                str_at(row, "collection"),
                str_at(row, "category"),
                reference_key(row),
            )
        });
        let count = references.len();
        let mut items = Vec::with_capacity(count + 6);
        for reference in references {
            let (id, version) = reference_key(reference);
            let matches = by_version
                .get(&(id, version))
                .map_or(&[][..], Vec::as_slice);
            let status = if matches
                .iter()
                .any(|(pinned, row)| *pinned && row["unavailable"].is_string())
            {
                " · Versi terkunci tidak tersedia"
            } else if reference["availability"] == "not-cached" {
                " · Belum ada di cache"
            } else if matches.iter().any(|(pinned, _)| *pinned) {
                " · Dikunci"
            } else if !matches.is_empty() {
                " · Dipilih"
            } else {
                ""
            };
            let title = format!(
                "{} · {id}@{version}{status}",
                str_at(reference, "collection")
            );
            let mut detail = format!(
                "{id}@{version} · {}\n{}",
                str_at(reference, "category"),
                reference_availability(reference),
            );
            for &(pinned, row) in matches {
                let _ = write!(detail, "\n{}", reference_choice(pinned, row, false));
            }
            let characteristics = str_at(reference, "characteristics");
            if !characteristics.is_empty() {
                let _ = write!(detail, "\n\n{characteristics}");
            }
            items.push(item(
                title,
                detail,
                go(Route::Reference(
                    serde_json::json!({ "id": id, "version": version }),
                )),
            ));
        }
        let selection_count = entries(&value, "selections").count();
        let pin_count = entries(&value, "pins").count();
        items.push(filter);
        items.extend([
            item("Pratinjau gambar tanpa koneksi", format!("Buka referensi pilihan untuk area desain saat ini. Jika belum dipilih, gunakan versi terkunci. Filter daftar tidak mengubah gambar yang dibuka.{surfaces}"), Action::Run(Invocation::read(&["refs", "preview", "--open"]).external(External::Viewer))).key('p'),
            item("Pilih penyimpanan referensi", format!("Penyimpanan saat ini: {} · Awalan R2: {prefix}\nBerkas asli, versi terkunci, dan cache tetap di tempatnya. Tidak ada pemindahan berkas.", storage_label(storage)), Form::command("Pratinjau pergantian penyimpanan", "Kosongkan awalan untuk mempertahankan nilai saat ini. Awalan baru hanya berlaku untuk R2.", vec![
                choice("Penyimpanan", "", storage, &["local", "r2"]), field("Awalan R2", "--prefix", "").optional(),
            ], Invocation::read(&["refs", "storage"]).result(confirm("--execute")))).key('d'),
            item("Tambah gambar lokal", "Impor berkas gambar atau folder tanpa mengunggahnya.", Form::command("Impor referensi", "Gunakan PNG, JPEG, atau WebP, misalnya refs/contoh.png. Duplikat tidak diimpor ulang. Tinjau impor sebelum menyimpan.", vec![
                field("Gambar atau folder", "", ""), field("ID kategori", "--category", ""), field("Koleksi", "--collection", "Personal").optional(),
                field("Tag", "--tag", "").optional(), field("Sumber", "--source", "").optional(), field("Tanggal pengambilan (YYYY-MM-DD)", "--captured", "").optional(),
                field("Asal-usul", "--provenance", "").optional(), field("Ciri visual", "--characteristics", "").optional(), field("Catatan adaptasi", "--adaptation", "").optional(),
            ], Invocation::write(&["refs", "add"]))).key('a'),
            item("Kunci versi referensi yang dipilih", "Kunci versi terverifikasi setelah memilih referensi utama. Versi yang sudah dikunci tidak diganti.", Form::command("Kunci referensi", "Pilih area desain setelah menentukan referensi utamanya. Gunakan CLI untuk mengganti versi yang sudah dikunci.", vec![
                choice("Area desain", "", "app-ui", SURFACES),
            ], Invocation::write(&["refs", "pin"]))),
            item("Sinkronkan referensi pilihan dan terkunci", "Pulihkan atau periksa isi referensi dalam cakupan saat ini. Berkas asli tidak diunggah.", write(&["refs", "sync"])),
        ]);
        let mut body =
            format!("{count} versi cocok · {selection_count} dipilih · {pin_count} dikunci");
        body.push_str(&filter_summary(
            filters,
            &[
                ("Pencarian", "--search"),
                ("Koleksi", "--collection"),
                ("Kategori", "--category"),
                ("Tag", "--tag"),
                ("Area desain", "--surface"),
            ],
        ));
        if count == 0 {
            body.push_str("\n\nKosongkan filter atau tekan A untuk menambah gambar lokal.");
        }
        Ok(Page::new("Pustaka referensi", body, items))
    }

    pub(super) fn reference(&self, reference: &Value) -> Result<Page> {
        let (id, version) = reference_key(reference);
        let selector = format!("{id}@{version}");
        let catalog = self.query(&["refs", "list", "--search", id])?;
        let reference = entries(&catalog, "references")
            .find(|row| reference_key(row) == (id, version))
            .ok_or_else(|| format!("{selector} tidak lagi ada di katalog. Kembali ke Pustaka referensi, lalu muat ulang atau sinkronkan."))?;
        let select = Invocation::write(&["refs", "select"]);
        let mut page = Page::new(format!("Referensi · {selector}"), reference_text(reference, &catalog), vec![
            item("Pratinjau gambar", "Buka versi ini di galeri lokal. Jika penampil tidak tersedia, Biner menampilkan jalur yang valid.", Action::Run(Invocation::read(&["refs", "preview", &selector, "--open"]).external(External::Viewer))).key('p'),
            item("Periksa dan tampilkan jalur lokal", "Periksa versi ini tanpa koneksi. Jika hilang atau tidak valid, pulihkan ke cache lalu coba lagi.", read(&["refs", "preview", &selector])),
            item("Pilih referensi ini untuk area desain", "Jadikan versi ini referensi utama atau tambahan untuk area desain yang dipilih.", Form::command("Pilih versi referensi", "Isi rencana penggunaan, misalnya susunan daftar. Penguncian versi untuk sprint dilakukan terpisah.", vec![
                choice("Area desain", "", "app-ui", SURFACES), choice("Versi", "", &selector, &[]),
                choice("Peran", "--role", "primary", &["primary", "optional"]), field("Rencana penggunaan", "--use", "").optional(),
            ], select)),
            item("Pulihkan versi ini ke cache", "Unduh atau periksa versi ini, lalu coba pratinjau lagi. Berkas asli tidak diunggah.", write(&["refs", "sync", &selector])),
        ]);
        page.json = Some(reference.clone());
        Ok(page)
    }

    pub(super) fn standards(&self) -> Result<Page> {
        let value = self.query(&["quality", "standards"])?;
        let reviews = self.query(&["quality", "show"]);
        let active =
            |id: &str| entries(&self.state, "surfaces").any(|surface| surface.as_str() == Some(id));
        let mut surfaces = entries(&value, "surfaces").collect::<Vec<_>>();
        surfaces.sort_by_key(|surface| !active(str_at(surface, "id")));
        let mut items = surfaces.into_iter().map(|surface| {
            let id = str_at(surface, "id");
            let name = str_at(surface, "title");
            let review = reviews.as_ref().ok().and_then(|review| {
                entries(review, "surfaces").find(|surface| surface["id"] == id)
            });
            let (status, detail) = match review {
                Some(review) => (review_status(review), visual_review_summary(review)),
                None if reviews.is_err() => ("Tidak tersedia", "Status peninjauan belum dapat dimuat. Buka standar untuk membaca kriterianya.".into()),
                None => ("Di luar cakupan", "Area ini tidak termasuk dalam peninjauan saat ini. Kriteria dan latihan tetap tersedia.".into()),
            };
            item(
                if active(id) { format!("{name} · Cakupan saat ini · {status}") } else { format!("{name} · {status}") },
                detail,
                go(Route::Standard(id.into())),
            )
        }).collect::<Vec<_>>();
        items.extend([
            item(
                "Periksa kesiapan masukan dan bukti",
                "Jalankan pemeriksaan awal untuk area yang disiapkan. Lulus pemeriksaan ini bukan hasil tinjauan visual atau persetujuan rilis.",
                read(&["quality", "preflight"]),
            ),
            item(
                "Lihat riwayat tinjauan",
                "Periksa status, bukti, pemeriksaan yang tidak lagi berlaku, dan catatan latihan.",
                read(&["quality", "show"]),
            ),
            item(
                "Tinjau desain",
                "Baca status tinjauan dan pratinjau instruksi desain untuk OMP.",
                go(Route::Design),
            ),
        ]);
        let mut body = String::from(
            "Latihan, tinjauan produk, dan persetujuan rilis adalah tindakan terpisah.",
        );
        if entries(&self.state, "surfaces").next().is_some() {
            body.insert_str(0, "Area dalam cakupan saat ini ditampilkan lebih dulu. ");
        }
        if let Err(error) = reviews {
            let _ = write!(
                body,
                "\n\nBuka standar untuk membaca kriterianya. Status tinjauan belum tersedia.\nDetail teknis: {error}"
            );
        }
        Ok(Page::new("Standar visual", body, items))
    }

    pub(super) fn standard(&self, id: &str) -> Result<Page> {
        let value = self.query(&["quality", "standards", id])?;
        let study = &value["study"];
        let review = self.query(&["quality", "show", id]);
        let mut body = match &review {
            Ok(value) => visual_review_summary(&value["surfaces"][0]),
            Err(error) => format!(
                "Baca kriteria di bawah ini. Status tinjauan belum tersedia.\nDetail teknis: {error}"
            ),
        };
        let markdown = str_at(&value, "standard");
        let _ = write!(body, "\n\n{markdown}");
        append_reviews(
            &mut body,
            &value,
            "Tinjauan terakhir yang dicatat · Bukan keputusan saat ini",
        );
        let _ = write!(
            body,
            "\n\nLatihan · {} × {} px\nSebelum: {}\nSesudah: {}",
            study["width"],
            study["height"],
            str_at(study, "failure"),
            str_at(study, "correction"),
        );
        let items = vec![
            item("Periksa kesiapan area ini", "Periksa masukan produk yang disiapkan tanpa menetapkan hasil tinjauan visual.", read(&["quality", "preflight", id])),
            item("Catat tinjauan visual produk", "Catat keputusan peninjau atas masukan produk yang disiapkan, bukan atas latihan.", Form::command("Catat tinjauan visual", "Gunakan bukti dari produk yang sebenarnya, misalnya bukti/tampilan-produk.png. Biner menolak masukan yang hilang atau tidak lagi berlaku.", vec![
                choice("Keputusan", "--decision", "pending", &["pending", "fail", "pass", "exclude"]), field("Peninjau", "--reviewer", ""),
                field("Berkas bukti", "--evidence", ""), field("Catatan tinjauan", "--note", ""), field("ID varian", "--variant", "").optional(),
            ], Invocation::write(&["quality", "review", id]))),
            item("Lihat riwayat tinjauan area ini", "Periksa hasil saat ini serta keputusan terdahulu untuk produk dan latihan.", read(&["quality", "show", id])),
            item("Ekspor gambar sebelum dan sesudah latihan", "Buat SVG latihan di folder lokal. Halaman berikutnya menampilkan jalur dan bisa membuka berkasnya.", Action::Run(Invocation::write(&["quality", "study", id, "--export"]).result(ResultView::Study))).key('p'),
            item("Catat tinjauan latihan", "Tinjau latihan dengan bukti nyata. Latihan tidak memenuhi syarat tinjauan produk atau rilis.", Form::command("Catat tinjauan latihan", "Tinjau latihan pada ukuran yang ditentukan sebelum mencatat keputusan. Contoh jalur bukti: bukti/latihan.png.", vec![
                choice("Keputusan", "--decision", "pending", &["pending", "fail", "pass"]), field("Peninjau", "--reviewer", ""),
                field("Berkas bukti", "--evidence", ""), field("Catatan tinjauan", "--note", ""),
            ], Invocation::write(&["quality", "review", id, "--practice"]))),
        ];
        let mut page = Page::new(
            format!("Standar visual · {}", str_at(&value, "title")),
            body,
            items,
        );
        page.compact_details = true;
        page.json = Some(value);
        Ok(page)
    }

    pub(super) fn design(&self) -> Page {
        let design = self.query(&["design", "show"]);
        let body = match &design {
            Ok(value) => design_summary(value),
            Err(error) => format!(
                "Status desain belum tersedia. Periksa cakupan sprint sebelum menyiapkan instruksi desain.\nDetail teknis: {error}"
            ),
        };
        let mut page = Page::new(
            "Serah terima desain",
            body,
            vec![
                item(
                    "Periksa serah terima yang tercatat",
                    "Baca status saat ini dan alasannya. Tekan J untuk melihat JSON yang memuat riwayat pengajuan dan bukti lengkap.",
                    read(&["design", "show"]),
                ),
                item(
                    "Siapkan instruksi Figma",
                    "Buka pratinjau instruksi desain untuk OMP. Biner tidak menjalankan model atau membuka koneksi MCP.",
                    prompt(&["design", "brief"]),
                )
                .key('p'),
                item(
                    "Impor versi hasil desain",
                    "Validasi hasil Figma dan buktinya sebelum ditinjau pemilik proyek.",
                    Form::command(
                        "Impor serah terima Figma",
                        "Masukkan jalur JSON relatif ke folder proyek, misalnya desain/hasil-figma.json. Hasil yang sudah ada tidak ditimpa.",
                        vec![field("Berkas JSON serah terima", "", "")],
                        Invocation::write(&["design", "import"]),
                    ),
                ),
                item(
                    "Catat keputusan pemilik proyek",
                    "Minta revisi atau setujui versi desain yang sedang ditinjau. Keduanya tidak memulai pengerjaan tugas.",
                    Form::command(
                        "Tinjau desain saat ini",
                        "Gunakan bukti dari versi yang sedang ditinjau, misalnya bukti/tinjauan-desain.png.",
                        vec![
                            choice("Keputusan", "--decision", "revise", &["revise", "approve"]),
                            field("Peninjau", "--reviewer", ""),
                            field("Berkas bukti", "--evidence", ""),
                            field("Catatan tinjauan", "--note", ""),
                        ],
                        Invocation::write(&["design", "review"]),
                    ),
                ),
                item(
                    "Periksa referensi yang dikunci",
                    "Buka pustaka untuk melihat referensi area desain terkait.",
                    go(Route::References(Vec::new())),
                ),
                item(
                    "Buka Standar visual",
                    "Baca kriteria pemeriksaan untuk setiap area desain terkait.",
                    go(Route::Standards),
                )
                .key('q'),
            ],
        );
        if let Ok(value) = &design {
            let pending =
                value["status"] == "pending" && entries(value, "history").next().is_some();
            let ready = match self.state["phase"].as_str() {
                Some("design" | "prototype") => matches!(
                    value["status"].as_str(),
                    Some("sample-approved" | "approved")
                ),
                Some("audit") => value["status"] == "approved",
                _ => false,
            };
            let inspect = page.items.remove(0);
            page.more.push(inspect);
            page.more.extend(page.items.drain(3..));
            if pending {
                let review = page.items.remove(2);
                page.items.insert(0, review);
            } else {
                page.items.remove(2);
            }
            if ready && let Some(id) = self.state["sprint_id"].as_str() {
                page.items.insert(
                    0,
                    item(
                        "Kembali ke sprint untuk lanjut",
                        "Catat hasil tahap ini untuk melanjutkan.",
                        go(Route::Sprint(id.into())),
                    ),
                );
            }
        }
        page.failed = design.is_err();
        page.json = design.ok();
        page
    }
}

fn filter_value<'a>(filters: &'a [String], flag: &str) -> &'a str {
    filters
        .iter()
        .filter_map(|arg| arg.split_once('='))
        .find_map(|(key, value)| (key == flag).then_some(value))
        .unwrap_or("")
}

fn filter_summary(filters: &[String], fields: &[(&str, &str)]) -> String {
    let values = fields
        .iter()
        .filter_map(|(label, flag)| {
            let value = filter_value(filters, flag);
            (!value.is_empty()).then(|| {
                let value = match *flag {
                    "--task" | "--platform" => choice_label(flag, value),
                    _ => value,
                };
                format!("{label}: {value}")
            })
        })
        .collect::<Vec<_>>();
    if values.is_empty() {
        "\nFilter: tidak ada".into()
    } else {
        format!("\nFilter: {}", values.join(" · "))
    }
}

fn string_list(value: &Value, key: &str) -> String {
    entries(value, key)
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

fn append_paths(body: &mut String, title: &str, value: &Value, key: &str) {
    let _ = write!(body, "\n\n{title}");
    let mut paths = entries(value, key).filter_map(Value::as_str).peekable();
    if paths.peek().is_none() {
        body.push_str("\n- Tidak ada yang tercatat");
    }
    for path in paths {
        let _ = write!(body, "\n- {path}");
    }
}

fn rule_switch(rule: &Value) -> &'static str {
    if rule["mandatory"] == true {
        "Wajib"
    } else if rule["enabled"] == true {
        "Aktif"
    } else {
        "Nonaktif"
    }
}

fn rule_scope(rule: &Value) -> String {
    let tasks = entries(rule, "task_kinds")
        .filter_map(Value::as_str)
        .map(|task| choice_label("--task", task))
        .collect::<Vec<_>>()
        .join(", ");
    let mut scope = format!(
        "Jenis tugas: {tasks} · Platform: {}",
        choice_label("--platform", str_at(rule, "platform"))
    );
    let capabilities = string_list(rule, "capabilities");
    if !capabilities.is_empty() {
        let _ = write!(scope, "\nMemerlukan: {capabilities}");
    }
    scope
}

fn reference_key(reference: &Value) -> (&str, u64) {
    (
        str_at(reference, "id"),
        reference["version"].as_u64().unwrap_or_default(),
    )
}

fn storage_label(storage: &str) -> &str {
    match storage {
        "r2" => "Cloudflare R2",
        "local" => "Lokal",
        _ => storage,
    }
}

fn reference_availability(reference: &Value) -> &str {
    match str_at(reference, "availability") {
        "unchecked-local" => "Berkas lokal ditemukan · Gunakan pratinjau untuk memeriksanya",
        "not-cached" => "Belum ada di cache · Pulihkan versi ini lalu coba pratinjau lagi",
        status => status,
    }
}

fn reference_choice(pinned: bool, row: &Value, show_version: bool) -> String {
    let label = if pinned { "Dikunci" } else { "Dipilih" };
    let role = choice_label("--role", str_at(row, "role"));
    let mut text = if show_version {
        let (id, version) = reference_key(row);
        format!("{label} · {role} · {id}@{version}")
    } else {
        format!("{label} · {} · {role}", str_at(row, "surface"))
    };
    let intended = str_at(row, "use");
    if !intended.is_empty() {
        let _ = write!(text, " · {intended}");
    }
    if let Some(reason) = row["unavailable"].as_str() {
        let _ = write!(
            text,
            "\n  Pulihkan versi ini sebelum digunakan.\n  Detail teknis: {reason}"
        );
    }
    text
}

fn reference_text(reference: &Value, catalog: &Value) -> String {
    let mut body = format!(
        "{} / {} · {} × {} px · {}\n{}",
        str_at(reference, "collection"),
        str_at(reference, "category"),
        reference["width"],
        reference["height"],
        str_at(reference, "format"),
        reference_availability(reference),
    );
    if let Some(path) = reference["path"].as_str() {
        let _ = write!(body, "\nJalur belum terverifikasi: {path}");
    }
    body.push_str("\n\nPenggunaan menurut area desain");
    let start = body.len();
    let key = reference_key(reference);
    for (group, pinned) in [("selections", false), ("pins", true)] {
        for row in entries(catalog, group).filter(|row| reference_key(row) == key) {
            let _ = write!(body, "\n{}", reference_choice(pinned, row, false));
        }
    }
    if body.len() == start {
        body.push_str("\nBelum dipilih atau dikunci.");
    }
    body.push_str("\n\nAsal-usul dan catatan");
    for (label, key) in [
        ("Sumber", "source"),
        ("Asal-usul", "provenance"),
        ("Tanggal pengambilan", "captured"),
        ("Ciri visual", "characteristics"),
        ("Adaptasi", "adaptation"),
    ] {
        let text = str_at(reference, key);
        if !text.is_empty() {
            let _ = write!(body, "\n{label}: {text}");
        }
    }
    let tags = string_list(reference, "tags");
    if !tags.is_empty() {
        let _ = write!(body, "\nTag: {tags}");
    }
    body
}

fn review_status(value: &Value) -> &str {
    match str_at(value, "status") {
        "pending" => "Menunggu tinjauan",
        "fail" => "Gagal",
        "pass" => "Lulus",
        "excluded" => "Dikecualikan",
        "" => "Belum diketahui",
        status => status,
    }
}

fn visual_review_summary(review: &Value) -> String {
    let mut body = format!(
        "Tinjauan produk · {}\nDetail teknis: {}",
        review_status(review),
        str_at(review, "reason")
    );
    for variant in entries(review, "variants").filter(|variant| variant["id"].is_string()) {
        let _ = write!(
            body,
            "\n\n{} · {}\nDetail teknis: {}",
            str_at(variant, "id"),
            review_status(variant),
            str_at(variant, "reason"),
        );
    }
    body
}

fn append_reviews(body: &mut String, value: &Value, title: &str) {
    let history = value["history"].as_array().map_or(&[][..], Vec::as_slice);
    let _ = write!(body, "\n\n{title} ({} catatan)", history.len());
    // Show the most recent evidence for each kind without burying the criteria in history.
    for (practice, mode) in [(false, "Produk"), (true, "Latihan")] {
        if let Some(record) = history
            .iter()
            .rev()
            .find(|record| record["practice"] == practice)
        {
            let _ = write!(
                body,
                "\n{mode} · {} · {}",
                choice_label("--decision", str_at(record, "decision")),
                str_at(record, "reviewer")
            );
            if let Some(sprint) = record["sprint"].as_str() {
                let _ = write!(body, " · Sprint {sprint}");
            }
            if let Some(variant) = record["variant"].as_str() {
                let _ = write!(body, " · {variant}");
            }
            let _ = write!(
                body,
                "\nBukti: {}\n{}",
                str_at(&record["evidence"], "path"),
                str_at(record, "note"),
            );
        }
    }
}

fn design_summary(value: &Value) -> String {
    let latest = value["history"]
        .as_array()
        .and_then(|history| history.last());
    let (status, label) = match str_at(value, "status") {
        "revision-requested" => (
            "Perlu revisi · Perbaiki desain di Figma sebelum mengimpor versi baru.",
            "Catatan pemilik proyek",
        ),
        "sample-approved" => (
            "Contoh disetujui · Lanjutkan desain dan audit di Figma. Pengerjaan tugas belum diizinkan.",
            "Detail teknis",
        ),
        "approved" => (
            "Desain disetujui · Kembali ke sprint untuk meninjau langkah berikutnya.",
            "Detail teknis",
        ),
        "stale" => (
            "Persetujuan atau hasil tidak lagi berlaku · Periksa cakupan dan bukti sebelum mengajukan ulang.",
            "Detail teknis",
        ),
        "pending" if latest.is_some() => (
            "Menunggu tinjauan · Periksa bukti sebelum mencatat keputusan pemilik proyek.",
            "Detail teknis",
        ),
        "pending" => (
            "Belum ada hasil · Impor berkas serah terima setelah hasil Figma tersedia.",
            "Detail teknis",
        ),
        "" => (
            "Status belum diketahui · Periksa catatan serah terima.",
            "Detail teknis",
        ),
        status => (status, "Detail teknis"),
    };
    let mut body = format!("{status}\n{label}: {}", str_at(value, "reason"));
    if let Some(latest) = latest {
        let handoff = &latest["handoff"];
        let stage = match str_at(handoff, "stage") {
            "sample" => "Contoh",
            "final" => "Akhir",
            stage => stage,
        };
        let _ = write!(
            body,
            "\n\nPengajuan saat ini · {} · {stage}\nBerkas Figma: {}\nLayar perwakilan: {}\nKondisi yang paling menantang: {}",
            str_at(handoff, "version"),
            str_at(handoff, "file"),
            str_at(handoff, "representative"),
            str_at(handoff, "demanding_state"),
        );
        append_paths(&mut body, "Bukti yang diajukan", handoff, "evidence");
        if let Some(reviewer) = latest["review"]["reviewer"].as_str() {
            let review = &latest["review"];
            let _ = write!(
                body,
                "\n\nKeputusan pemilik proyek yang tercatat · {} · {reviewer}\nBukti: {}\n{}",
                choice_label("--decision", str_at(review, "decision")),
                str_at(&review["evidence"], "path"),
                str_at(review, "note"),
            );
        }
    }
    body.push_str("\n\nPersetujuan desain tidak memulai pengerjaan tugas.");
    body
}
