mod library;

use super::*;

const PLATFORMS: &[&str] = &["web", "ios", "mixed"];
const TARGETS: &[&str] = &["", "web", "ios"];
const SURFACES: &[&str] = VISUAL_CHOICES.split_first().unwrap().1;
const VISUAL_CHOICES: &[&str] = &[
    "",
    "app-ui",
    "app-icon",
    "app-store-screenshots",
    "landing-page",
    "illustrations",
    "onboarding",
    "paywall",
];
const TASK_KINDS: &[&str] = &["", "ui", "logic", "export", "bug-fix"];

fn field(label: &'static str, flag: &'static str, value: impl Into<String>) -> Field {
    Field::text(label, flag, value)
}
fn choice(
    label: &'static str,
    flag: &'static str,
    value: &str,
    choices: &'static [&'static str],
) -> Field {
    field(label, flag, value).choice(choices)
}
fn read(args: &[&str]) -> Action {
    Action::Run(Invocation::read(args))
}
fn write(args: &[&str]) -> Action {
    Action::Run(Invocation::write(args))
}
fn prompt(args: &[&str]) -> Action {
    Action::Run(Invocation::read(args).result(ResultView::Prompt))
}
fn go(route: Route) -> Action {
    Action::Open(route)
}
fn item(label: impl Into<String>, detail: impl Into<String>, action: Action) -> Item {
    Item::new(label, detail, action)
}
fn str_at<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}
fn entries<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value[key].as_array().into_iter().flatten()
}
fn confirm(flag: &'static str) -> ResultView {
    ResultView::Confirm { flag, digest: None }
}

impl App {
    pub(super) fn page(&self, route: Route) -> Page {
        let result = match &route {
            Route::Home => Ok(self.home()),
            Route::Learn => Ok(self.learn()),
            Route::Map => Ok(self.map()),
            Route::Files => Ok(self.files()),
            Route::Discovery => Ok(self.discovery()),
            Route::Prompts => self.prompts(),
            Route::Setup => Ok(self.setup()),
            Route::Sprints => self.sprints(),
            Route::Sprint(id) => self.sprint(id),
            Route::Task => self.task(),
            Route::Rules(filter) => self.rules(filter),
            Route::Rule(id, enabled) => self.rule(id, *enabled),
            Route::Presets => self.presets(),
            Route::Omp => Ok(self.omp()),
            Route::References(filter) => self.references(filter),
            Route::Reference(reference) => self.reference(reference),
            Route::Standards => self.standards(),
            Route::Standard(surface) => self.standard(surface),
            Route::Design => Ok(self.design()),
        };
        let mut page = result.unwrap_or_else(|error| {
            let mut page = Page::new(
                "Halaman tidak tersedia",
                format!("Periksa proyek lalu coba lagi.\nDetail teknis: {error}"),
                vec![item(
                    "Coba lagi",
                    "Muat ulang proyek dan buka kembali halaman ini.",
                    Action::Refresh,
                )],
            );
            page.failed = true;
            page
        });
        page.route = Some(route);
        page.guard = Some(self.guard());
        page
    }

    fn home(&self) -> Page {
        let state = str_at(&self.state, "project_state");
        let action = str_at(&self.state, "action");
        let id = self.state["sprint_id"].as_str();
        let blocker = entries(&self.state, "blockers").find_map(Value::as_str);
        let gap = entries(&self.state, "evidence_gaps").find_map(Value::as_str);
        let blocked = state == "blocked" || self.state["blocked"] == true || blocker.is_some();
        let eligible = self.state["can_resume"] == true && !blocked && gap.is_none();
        let existing = self.existing_documents();
        let files = || {
            item(
                "Periksa berkas proyek",
                "Periksa folder, akar proyek, dan berkas yang diperlukan. Tab untuk detail.",
                go(Route::Files),
            )
        };
        let discovery = || {
            item(
                "Cari atau uji ide",
                "Pilih masalah atau ide untuk diteliti. Buat prompt riset untuk OMP.",
                go(Route::Discovery),
            )
        };
        let setup = || {
            item(
                if existing {
                    "Tinjau proyek yang ada"
                } else {
                    "Siapkan proyek"
                },
                "Tinjau berkas sebelum membuat proyek atau mengadopsi dokumen.",
                go(Route::Setup),
            )
        };
        let sprints = || {
            item(
                "Semua sprint",
                "Lihat rencana, tugas, bukti pengujian, dan riwayat sprint.",
                go(Route::Sprints),
            )
            .key('i')
        };
        let mut items = Vec::with_capacity(4);
        let mut more = Vec::new();
        let lead = match (state, id) {
            ("invalid", _) => files(),
            ("conflict", _) | ("planned", None) => item(
                "Pilih sprint",
                "Buka daftar untuk meninjau sprint. Pilihan belum ditetapkan.",
                go(Route::Sprints),
            ),
            _ if action == "select sprint" => item(
                "Pilih sprint",
                "Buka daftar untuk meninjau sprint. Pilihan belum ditetapkan.",
                go(Route::Sprints),
            ),
            (_, Some(id)) if blocked => item(
                "Periksa hambatan",
                "Tekan Tab untuk membaca penyebabnya. Buka sprint untuk meninjau cara mengatasinya.",
                go(Route::Sprint(id.into())),
            ),
            (_, Some(id)) if gap.is_some() => item(
                "Periksa bukti yang kurang",
                "Tekan Tab untuk melihat bukti yang perlu dilengkapi sebelum melanjutkan.",
                go(Route::Sprint(id.into())),
            ),
            ("paused", Some(id)) if eligible => item(
                "Tinjau sprint yang dijeda",
                "Periksa tahap terakhir. Melanjutkan sprint perlu konfirmasi terpisah.",
                go(Route::Sprint(id.into())),
            ),
            ("planned", Some(id)) => item(
                "Tinjau rencana sprint",
                "Periksa tujuan dan tugas. Sprint baru dimulai setelah dikonfirmasi.",
                go(Route::Sprint(id.into())),
            ),
            ("empty" | "legacy", _) => match self.state["decision"].as_str() {
                Some("STOP") => item(
                    "Lihat keputusan berhenti",
                    "Keputusan STOP tercatat. Tidak ada persetujuan untuk membangun proyek.",
                    go(Route::Files),
                ),
                Some("TEST") => item(
                    "Uji ulang ide",
                    "Keputusan TEST tercatat. Pilih prompt untuk menguji peluang sekali lagi.",
                    go(Route::Prompts),
                ),
                Some("BUILD") => setup(),
                _ if existing || self.state["task_kind"] == "setup" => setup(),
                _ => discovery(),
            },
            ("configured", _) => item(
                "Rencanakan sprint pertama",
                "Satu sprint berisi beberapa tugas untuk satu tujuan. Mulai dari satu tugas kecil.",
                go(Route::Sprints),
            ),
            ("completed", _) => item(
                "Rencanakan sprint lanjutan",
                "Buka sprint selesai lalu tekan N untuk melanjutkan. Tekan A untuk rencana terpisah.",
                go(Route::Sprints),
            ),
            (_, Some(id)) => {
                let label = (state == "active" && eligible)
                    .then(|| next_label(action))
                    .flatten();
                item(
                    label.unwrap_or("Periksa sprint"),
                    if label.is_some() {
                        "Buka sprint untuk meninjau tindakan berikutnya. Belum ada perubahan."
                    } else {
                        "Periksa status dan rincian sprint sebelum memilih tindakan."
                    },
                    go(Route::Sprint(id.into())),
                )
            }
            _ => files(),
        };
        items.push(lead);
        let unconfigured = matches!(state, "empty" | "legacy");
        if unconfigured {
            if matches!(items[0].action, Some(Action::Open(Route::Discovery))) {
                items.push(setup());
            } else {
                items.push(discovery());
                if !matches!(items[0].action, Some(Action::Open(Route::Setup))) {
                    more.push(setup());
                }
            }
        } else {
            more.push(discovery());
        }
        if matches!(items[0].action, Some(Action::Open(Route::Sprints))) {
            items[0].key = Some('i');
        } else if matches!(
            state,
            "active" | "paused" | "blocked" | "planned" | "completed" | "configured" | "conflict"
        ) {
            items.push(sprints());
        } else {
            more.push(sprints());
        }
        if !matches!(items[0].action, Some(Action::Open(Route::Files))) {
            more.push(files());
        }
        if eligible
            && matches!(state, "active" | "paused")
            && matches!(items[0].action, Some(Action::Open(Route::Sprint(_))))
        {
            items[0].aliases = "resume continue lanjut";
        } else {
            let mut resume = Item::disabled(
                "Lanjutkan sprint",
                blocker.or(gap).map_or_else(
                    || {
                        "Hanya sprint aktif atau dijeda yang memenuhi syarat bisa dilanjutkan."
                            .to_owned()
                    },
                    |reason| format!("Periksa hambatan terlebih dahulu. Detail teknis: {reason}"),
                ),
            );
            resume.aliases = "resume continue lanjut";
            more.push(resume);
        }
        items.extend([
            item(
                "Ganti folder",
                "Tinjau folder lain dan akar proyek sebelum berpindah.",
                self.directory_form(),
            )
            .key('w'),
            item(
                "Semua alat",
                "Cari tindakan, pustaka, atau panduan dengan mengetik namanya.",
                Action::Palette,
            )
            .key('/'),
        ]);
        more.extend([
            item(
                "Panduan",
                "Pilih pertanyaan untuk melihat contoh dan membuka alat yang sesuai.",
                go(Route::Learn),
            )
            .key('l'),
            item(
                "Peta alur",
                "Lihat seluruh alur dari ide hingga sprint lanjutan.",
                go(Route::Map),
            )
            .key('m'),
            item(
                "Pustaka referensi",
                "Lihat gambar, penyimpanan, dan versi yang dipilih.",
                go(Route::References(Vec::new())),
            ),
            item(
                "Pustaka aturan",
                "Periksa aturan yang berlaku dan templatnya.",
                go(Route::Rules(Vec::new())),
            )
            .key('r'),
            item(
                "Konteks OMP",
                "Periksa urutan baca dan instruksi untuk OMP.",
                go(Route::Omp),
            )
            .key('o'),
            item(
                "Standar visual",
                "Periksa kajian, kriteria, dan bukti kualitas.",
                go(Route::Standards),
            )
            .key('q'),
            item(
                "Muat ulang proyek",
                "Baca ulang status proyek dari folder ini.",
                Action::Refresh,
            )
            .key('\x12'),
        ]);
        let mut page = Page::new("Beranda", self.summary(), items);
        page.more = more;
        page
    }

    pub(super) fn needs_sprint_choice(&self) -> bool {
        self.state["action"] == "select sprint"
            || self.state["project_state"] == "conflict"
            || (self.state["project_state"] == "planned" && !self.state["sprint_id"].is_string())
    }

    pub(super) fn existing_documents(&self) -> bool {
        self.state["project_state"] == "legacy"
            || self.state["invocation"] == "biner import --existing"
    }

    fn summary(&self) -> String {
        use std::fmt::Write as _;
        let mut text = format!(
            "Folder kerja: {}\nAkar proyek: {}\nStatus: {}",
            self.cwd.display(),
            self.root.display(),
            display_label(str_at(&self.state, "project_state"))
        );
        if let Some(id) = self.state["sprint_id"].as_str() {
            let _ = write!(text, "\nSprint: {id}");
        }
        if let Some(goal) = &self.sprint_title {
            let _ = write!(text, "\nTujuan: {goal}");
        }
        if let Some(title) = self.state["task_title"].as_str() {
            let _ = write!(text, "\nTugas {}: {title}", str_at(&self.state, "task_id"));
        }
        if let Some(decision) = self.state["decision"].as_str() {
            let _ = write!(
                text,
                "\nKeputusan: {}",
                choice_label("--decision", decision)
            );
        }
        for (key, title) in [("blockers", "Hambatan"), ("evidence_gaps", "Bukti kurang")] {
            for value in entries(&self.state, key).filter_map(Value::as_str) {
                let _ = write!(text, "\n{title}: {value}");
            }
        }
        if let Some(action) = self.state["action"].as_str() {
            let _ = write!(text, "\nDetail teknis: {action}");
        }
        if let Some(invocation) = self.state["invocation"].as_str() {
            let _ = write!(text, "\nPerintah: {invocation}");
        }
        text
    }

    fn files(&self) -> Page {
        let mut items = vec![item(
            "Periksa kondisi proyek",
            "Lihat struktur proyek, status pekerjaan, dan rincian pemulihan.",
            read(&["workspace", "inspect"]),
        )];
        if self.state["invocation"].as_str() == Some("biner workspace recover --plan") {
            items.insert(0, item("Tinjau pemulihan perubahan yang terputus", "Periksa jurnal dan digest persetujuan. Pemulihan tidak membuang perubahan dari luar tanpa pemberitahuan.", Action::Run(Invocation::read(&["workspace", "recover", "--plan"]).result(ResultView::Confirm { flag: "--execute", digest: Some(("approval_digest", "--approve")) }))));
        }
        let mut paths = vec!["biner.toml", "biner.workflow.json", "AGENTS.md"];
        for path in entries(&self.state, "required_files").filter_map(Value::as_str) {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        items.extend(
            paths
                .into_iter()
                .map(|path| match super::super::safe(&self.root, path) {
                    Ok(file) if file.is_file() => item(
                        path,
                        "Baca berkas proyek ini di terminal.",
                        Action::File(path.into()),
                    ),
                    Ok(_) => Item::disabled(
                        path,
                        format!("Berkas tidak ditemukan di {}.", self.root.display()),
                    ),
                    Err(error) => Item::disabled(
                        path,
                        format!("Periksa akses berkas. Detail teknis: {error}"),
                    ),
                }),
        );
        Page::new("Berkas proyek", self.summary(), items)
    }

    fn discovery(&self) -> Page {
        let mut items = Vec::new();
        for (mode, title, description) in [
            (
                "no-idea",
                "Belum punya ide",
                "Mulai dari orang yang bisa Anda hubungi dan masalah yang sering mereka hadapi.",
            ),
            (
                "known-problem",
                "Sudah tahu masalahnya",
                "Cari contoh masalah berulang, siapa yang mau membayar, dan solusi yang dipakai sekarang.",
            ),
            (
                "existing-idea",
                "Sudah punya ide",
                "Uji ide dengan bukti bertanggal dan percobaan murah.",
            ),
            (
                "validated-opportunity",
                "Peluang sudah teruji",
                "Catat apa yang sudah terbukti dan cari pengujian lanjutan termurah.",
            ),
        ] {
            items.push(item(
                title,
                description,
                Form::command(
                    title,
                    "Contoh: lima pemilik toko yang saya kenal. Enter menampilkan prompt riset. Kosongkan bidang untuk memakai preferensi tersimpan atau nilai bawaan.",
                    vec![
                        field("Siapa yang bisa dihubungi dan caranya", "--reach", "").optional(),
                        field("Masalah, ide, atau bukti yang diamati", "--idea", "").optional(),
                        field("Pasar", "--market", "").optional(),
                        field("Pendiri", "--founder", "").optional(),
                        field("Anggaran akuisisi", "--budget", "").optional(),
                        field("Tujuan", "--goal", "").optional(),
                        choice(
                            "Pilihan platform",
                            "--platform",
                            "",
                            &["", "open", "web", "ios", "mixed"],
                        )
                        .optional(),
                    ],
                    Invocation::read(&["discover", "--mode", mode]).result(ResultView::Prompt),
                ),
            ));
        }
        items.extend([
            item("Ubah preferensi riset", "Atur nilai bawaan prompt riset di docs/discovery/PREFERENCES.json tanpa mengubah keputusan produk.", Form::command("Preferensi riset", "Kosongkan bidang untuk mempertahankan nilai sebelumnya. Tinjau perubahan sebelum mengonfirmasi.", vec![
                field("Orang yang bisa dihubungi", "--reach", "").optional(), field("Pasar", "--market", "").optional(),
                field("Pendiri", "--founder", "").optional(), field("Anggaran akuisisi", "--budget", "").optional(),
                field("Tujuan", "--goal", "").optional(), choice("Platform", "--platform", "", &["", "open", "web", "ios", "mixed"]).optional(),
            ], Invocation::write(&["discover", "--save-preferences"]).result(ResultView::Prompt))).key('e'),
            item("Pustaka prompt", "Tinjau, salin, atau simpan prompt sesuai tugas.", go(Route::Prompts)).key('l'),
            import_item(),
            item("Tinjau keputusan pemilik", "Tinjau STOP, TEST, atau BUILD sebelum mencatatnya. Rekomendasi bukan persetujuan.", Form::command("Tinjau keputusan pemilik", "Pilih keputusan yang diambil pemilik. Enter membuka pratinjau tanpa menyimpan.", vec![choice("Keputusan pemilik", "--decision", "", &["", "stop", "test", "build"])], Invocation::read(&["import"]).result(ResultView::Imported))),
            item("Siapkan proyek", "Buka panduan persiapan atau adopsi dokumen proyek yang dikenali.", go(Route::Setup)),
        ]);
        Page::new(
            "Cari atau uji ide",
            "Pilih sesuai informasi yang Anda miliki. Prompt riset tidak memberi izin kerja atau memajukan sprint.",
            items,
        )
    }

    fn prompts(&self) -> Result<Page> {
        let value = self.query(&["prompts"])?;
        let mut items = entries(&value, "prompts")
            .filter_map(|entry| {
                let id = entry["id"].as_str()?;
                let title = entry["title"].as_str().unwrap_or(id);
                let target = entry["target"].as_str().unwrap_or("agent");
                let mut detail = format!(
                    "Sasaran: {target}\nHasil yang diharapkan: {}\nBerikutnya: {}",
                    str_at(entry, "expected_output"),
                    str_at(entry, "next_step")
                );
                let required = entries(entry, "inputs")
                    .filter(|input| input["required"] == true)
                    .filter_map(|input| input["key"].as_str())
                    .collect::<Vec<_>>();
                if !required.is_empty() {
                    detail.push_str(&format!("\nKonteks wajib: {}", required.join(", ")));
                }
                let fields = entries(entry, "inputs")
                    .filter_map(|input| {
                        let key = input["key"].as_str()?;
                        let mut field = Field::text(
                            format!("{key} · {}", str_at(input, "description")),
                            "--input",
                            "",
                        );
                        field.input_key = Some(key.into());
                        // The CLI can satisfy required inputs from recorded decisions or live context.
                        field.required = false;
                        Some(field)
                    })
                    .collect::<Vec<_>>();
                let action = if fields.is_empty() {
                    prompt(&["prompts", id])
                } else {
                    Form::command(
                        title,
                        "Bidang kosong memakai konteks tersimpan jika ada. Enter menampilkan prompt atau daftar masukan yang masih diperlukan.",
                        fields,
                        Invocation::read(&["prompts", id]).result(ResultView::Prompt),
                    )
                };
                Some(item(title, detail, action))
            })
            .collect::<Vec<_>>();
        let library = "docs/prompts/LIBRARY.json";
        let editor = if super::super::safe(&self.root, library).is_ok_and(|path| path.is_file()) {
            item(
                "Sunting pustaka prompt proyek",
                format!("Buka {library} dengan $VISUAL atau $EDITOR."),
                Action::Edit(library.into()),
            )
        } else {
            item(
                "Ekspor pustaka prompt untuk disunting",
                format!("Buat {library} tanpa menimpa berkas yang ada."),
                Action::Run(
                    Invocation::write(&["prompts", "--export-library", library])
                        .result(ResultView::PromptLibrary),
                ),
            )
        };
        items.push(editor.key('e'));
        let mut page = Page::new(
            "Pustaka prompt",
            format!(
                "Sumber: {}\nTinjau prompt sebelum menyalin atau menyimpannya.",
                str_at(&value, "source"),
            ),
            items,
        );
        page.json = Some(value);
        Ok(page)
    }

    fn setup(&self) -> Page {
        let platform = match str_at(&self.state, "platform") {
            "iOS" => "ios",
            "Mixed" => "mixed",
            _ => "web",
        };
        let mut page = Page::new(
            "Siapkan proyek",
            format!(
                "Folder: {}\nTinjau kebutuhan, siapkan berkas alur kerja, atau periksa dokumen yang sudah ada.",
                self.root.display()
            ),
            vec![
                item(
                    "Tinjau kebutuhan proyek",
                    "Pilih Web, iOS, atau Campuran lalu periksa teknologi dan alat yang diperlukan.",
                    Form::command(
                        "Panduan persiapan",
                        "Periksa kebutuhan sebelum menulis berkas. Mode manual memerlukan setidaknya satu penggantian. Alat tidak dipasang dan akses penyedia tidak diperiksa.",
                        vec![
                            choice("Platform", "--platform", platform, PLATFORMS),
                            choice(
                                "Templat",
                                "--preset",
                                "starter",
                                &["starter", "existing", "manual"],
                            ),
                            field("Penggantian (TABLE:NAME=DETAIL)", "--select", "").optional(),
                            field("Penggantian lain", "--select", "").optional(),
                        ],
                        Invocation::read(&["discover", "--setup"]).result(confirm("--execute")),
                    ),
                ),
                item(
                    "Pratinjau inisialisasi proyek",
                    format!(
                        "Periksa berkas yang perlu dibuat di {}. Dokumen yang ada tetap disimpan.",
                        self.root.display()
                    ),
                    Form::command(
                        "Inisialisasi proyek",
                        format!(
                            "Folder: {}. Kosongkan nama untuk memakai nama proyek atau folder. Enter menampilkan rencana berkas.",
                            self.root.display()
                        ),
                        vec![
                            choice("Platform", "--platform", platform, PLATFORMS),
                            field("Nama proyek", "--name", str_at(&self.state, "project_name"))
                                .optional(),
                        ],
                        Invocation::read(&["init", "--plan"]).result(confirm("--execute")),
                    ),
                ),
                item(
                    "Pratinjau adopsi dokumen",
                    "Periksa dokumen yang dikenali dan tujuannya. Adopsi tidak menetapkan STOP, TEST, atau BUILD.",
                    Action::Run(
                        Invocation::read(&["import", "--existing"]).result(ResultView::Imported),
                    ),
                ),
                import_item(),
                item(
                    "Tinjau migrasi proyek lama",
                    "Periksa rencana berkas dan digest persetujuan sebelum migrasi.",
                    Form::command(
                        "Pratinjau migrasi",
                        "Kosongkan sumber hanya jika bisa dideteksi. Biner mencari ID dan sasaran jika memungkinkan. Tinjau semua berkas sebelum menerapkan.",
                        vec![
                            field("Sumber lama", "--source", "").optional(),
                            field("ID sprint", "--id", "").optional(),
                            choice("Platform", "--platform", "", TARGETS).optional(),
                        ],
                        Invocation::read(&["workspace", "migrate", "--plan"]).result(
                            ResultView::Confirm {
                                flag: "--execute",
                                digest: Some(("approval_digest", "--approve")),
                            },
                        ),
                    ),
                ),
            ],
        );
        let preferred = if self.existing_documents() {
            ["import", "--existing"]
        } else {
            ["init", "--plan"]
        };
        page.selected = page
            .items
            .iter()
            .position(|item| {
                let invocation = match &item.action {
                    Some(Action::Run(cmd)) => cmd,
                    Some(Action::Form(form)) => match &form.target {
                        FormTarget::Run(cmd) => cmd,
                        _ => return false,
                    },
                    _ => return false,
                };
                invocation.args == preferred
            })
            .unwrap_or_default();
        page
    }

    fn plan_sprint(&self, previous: Option<&Value>, suggested_id: &str) -> Result<Item> {
        let mut cmd = Invocation::write(&["sprint", "new"]);
        let (title, kind, help, key) = if let Some(sprint) = previous {
            let id = str_at(sprint, "id");
            cmd.args.extend(["--after".into(), id.into()]);
            (
                "Rencanakan sprint lanjutan",
                "improvement",
                format!(
                    "Setelah {id}: {}. Buat tujuan dan tugas baru, misalnya impor pesanan dan baca daftar. Pengujian lama tidak ikut disalin.",
                    str_at(sprint, "outcome")
                ),
                'n',
            )
        } else {
            (
                "Rencanakan sprint baru",
                "feature",
                "Contoh tujuan: Impor pesanan. Tugas pertama: Baca daftar pesanan. Pilih bagian visual untuk pekerjaan desain.".into(),
                'a',
            )
        };
        let mut fields = vec![
            field("Tujuan", "--goal", ""),
            field("Tugas pertama", "--task", ""),
            field("ID sprint", "", suggested_id),
        ];
        if super::super::project(&self.root)?
            .is_some_and(|p| p.platform == super::super::Platform::Mixed)
        {
            fields.push(choice("Sasaran", "--platform", "", TARGETS));
        }
        fields.extend([
            choice(
                "Jenis sprint",
                "--kind",
                kind,
                &[
                    "mvp",
                    "feature",
                    "bug-fix",
                    "improvement",
                    "redesign",
                    "refactor",
                    "custom",
                ],
            ),
            choice("Bagian visual", "--surface", "", VISUAL_CHOICES).optional(),
            choice("Jenis tugas", "--task-kind", "", TASK_KINDS).optional(),
            field("Tugas kedua", "--task", "").optional(),
            field("Tugas ketiga", "--task", "").optional(),
            field("Kriteria penerimaan", "--acceptance", "").optional(),
        ]);
        Ok(item(
            title,
            if let Some(sprint) = previous {
                format!("Hasil: {}\n\nBuat rencana terpisah yang terhubung ke sprint ini. Tugas dan bukti lama tetap utuh.", str_at(sprint, "outcome"))
            } else {
                "Satu sprint berisi beberapa tugas untuk satu tujuan. Simpan rencana, lalu mulai sprint secara terpisah.".into()
            },
            Form::command(title, help, fields, cmd),
        ).key(key))
    }

    fn sprints(&self) -> Result<Page> {
        match str_at(&self.state, "project_state") {
            "empty" | "legacy" => {
                return Ok(Page::new(
                    "Semua sprint",
                    "Satu sprint berisi beberapa tugas untuk satu tujuan. Setelah proyek siap, tekan I untuk kembali. Menyimpan rencana tidak memulai pekerjaan.",
                    vec![
                        item(
                            "Siapkan proyek",
                            "Tinjau inisialisasi proyek atau adopsi dokumen di folder ini terlebih dahulu.",
                            go(Route::Setup),
                        ),
                        item(
                            "Cari atau uji ide",
                            "Teliti masalahnya sebelum memilih proyek.",
                            go(Route::Discovery),
                        ),
                        item(
                            "Lihat peta alur",
                            "Jelajahi tahapan tanpa memulai pekerjaan.",
                            go(Route::Map),
                        ),
                    ],
                ));
            }
            "invalid" => {
                return Ok(Page::new(
                    "Semua sprint",
                    self.summary(),
                    vec![item(
                        "Periksa berkas proyek",
                        "Selesaikan masalah proyek sebelum merencanakan sprint.",
                        go(Route::Files),
                    )],
                ));
            }
            _ => {}
        }
        let value = self.query(&["sprint", "list"])?;
        let picking = self.needs_sprint_choice();
        let mut items = entries(&value, "sprints")
            .filter_map(|sprint| {
                let id = sprint["id"].as_str()?;
                let (mut detail, done, total) = sprint_summary(sprint);
                let status = str_at(sprint, "status");
                if status == "completed" {
                    detail.insert_str(
                        0,
                        "Buka lalu tekan N untuk merencanakan sprint lanjutan.\n\n",
                    );
                }
                Some(item(
                    format!("{done}/{total}  {} · {id}", display_label(status)),
                    detail,
                    go(Route::Sprint(id.into())),
                ))
            })
            .collect::<Vec<_>>();
        let body = if items.is_empty() {
            "Belum ada sprint. Satu sprint berisi beberapa tugas untuk satu tujuan.".into()
        } else if picking {
            let mut body = "Pilih sprint untuk ditinjau. Membukanya tidak mengubah status atau menetapkan pilihan.".to_owned();
            append_values(&mut body, &self.state, "blockers", "Konflik");
            body
        } else {
            "Pilih sprint untuk meninjau tahap, bukti pengujian, dan tugasnya.".into()
        };
        let mut number = items.len() + 1;
        let mut id = format!("sprint-{number:03}");
        while value["sprints"].as_array().is_some_and(|sprints| {
            sprints
                .binary_search_by(|sprint| str_at(sprint, "id").cmp(&id))
                .is_ok()
        }) {
            number += 1;
            id = format!("sprint-{number:03}");
        }
        let plan = self.plan_sprint(None, &id)?;
        if picking || self.state["project_state"] == "completed" {
            items.push(plan);
        } else {
            items.insert(0, plan);
        }
        let mut page = Page::new(
            if picking {
                "Pilih sprint"
            } else {
                "Semua sprint"
            },
            body,
            items,
        );
        let selected = if picking {
            ["active", "paused", "blocked", "planned"]
                .into_iter()
                .find_map(|status| {
                    entries(&value, "sprints")
                        .find(|sprint| sprint["status"] == status)
                        .and_then(|sprint| sprint["id"].as_str())
                })
        } else {
            self.state["sprint_id"].as_str()
        };
        if let Some(id) = selected
            && let Some(index) = page.items.iter().position(|item| {
                matches!(&item.action, Some(Action::Open(Route::Sprint(candidate))) if candidate == id)
            })
        {
            page.selected = index;
        }
        page.json = Some(value);
        Ok(page)
    }

    fn sprint(&self, id: &str) -> Result<Page> {
        let value = self.query(&["sprint", "show", id])?;
        let sprint = &value["sprint"];
        let status = str_at(sprint, "status");
        let phase = str_at(sprint, "phase");
        let current = self.state["sprint_id"].as_str() == Some(id);
        let active_conflict = status == "active" && self.state["project_state"] == "conflict";
        let needs_inspection = (current && state_warnings(&self.state))
            || (status != "completed" && self.state["project_state"] == "invalid");
        let qa_evidence = sprint["qa"]["evidence"].as_str();
        let record = || {
            item(
                "Periksa catatan sprint",
                "Enter membuka rekaman sprint dan riwayat tugas dalam JSON.",
                Action::Json,
            )
        };
        let review = || {
            qa_evidence.map(|path| item(
                "Tinjau bukti pengujian sprint",
                format!("Enter membuka {path}. Membaca bukti tidak mengulang pengujian atau menerbitkan hasil."),
                Action::File(path.into()),
            ))
        };
        let leading_record = (needs_inspection && status != "blocked")
            || (current
                && status == "active"
                && matches!(phase, "review" | "release")
                && qa_evidence.is_none());
        let mut items = Vec::new();
        if status == "completed" {
            let suggested = format!("{}-next", &id[..id.len().min(75)]);
            items.push(self.plan_sprint(Some(sprint), &suggested)?);
        } else if status == "blocked" {
            items.push(item(
                "Catat penyelesaian hambatan",
                "Selesaikan hambatan di luar Biner. Enter membuka formulir; konfirmasi mencoba melanjutkan sprint ini.",
                Form::command(
                    "Catat penyelesaian hambatan",
                    "Catat cara hambatan diselesaikan. Biner tetap memeriksa syarat untuk melanjutkan.",
                    vec![field("Cara hambatan diselesaikan", "--resolved", "")],
                    Invocation::write(&["sprint", "resume", id]),
                ),
            ));
        } else if active_conflict {
            items.push(item(
                "Pertahankan sprint ini sebagai sprint aktif",
                "Enter meminta ID yang sama persis. Konfirmasi menjeda sprint aktif lain tanpa menghapusnya.",
                Action::Form(Form::new(
                    "Selesaikan konflik sprint aktif",
                    format!("Ketik {id} untuk mempertahankan sprint ini dan menjeda sprint aktif lain."),
                    vec![field("ID sprint", "", "")],
                    FormTarget::ConfirmExact {
                        id: id.into(),
                        invocation: Invocation::write(&["sprint", "resume", id, "--resolve"]),
                    },
                )),
            ));
        }
        if leading_record {
            items.push(record());
        }
        if status == "planned" {
            items.push(item("Mulai sprint ini", "Enter membuka konfirmasi untuk memulai sprint ini. Biner memeriksa konflik dan syaratnya sebelum memulai.", write(&["sprint", "start", id])));
        } else if status == "paused" {
            items.push(item("Lanjutkan sprint ini", "Enter membuka konfirmasi untuk sprint ini. Biner memeriksa sprint aktif lain dan bukti yang diperlukan.", write(&["sprint", "resume", id])));
        } else if status == "active" && current {
            match phase {
                "references" => items.push(item("Pilih referensi", "Enter membuka pustaka referensi. Pilih dan sematkan gambar untuk permukaan visual yang dikerjakan.", go(Route::References(Vec::new())))),
                "design" | "prototype" | "audit" => items.push(item("Tinjau desain", "Enter membuka catatan desain. Persetujuan desain tetap keputusan terpisah dari pemilik proyek.", go(Route::Design))),
                "development" => items.push(item("Buka tugas", "Enter membuka rincian tugas dan bukti yang sudah dicatat. Membuka rincian tidak memulai pekerjaan.", go(Route::Task))),
                "review" | "release" => {
                    if let Some(proof) = review() {
                        items.push(proof);
                    }
                    items.push(item("Tinjau penilaian kualitas", "Enter membuka pemeriksaan kesiapan, penilaian pemilik proyek, dan riwayatnya. Tidak ada rilis yang dijalankan.", go(Route::Standards)));
                }
                _ => {}
            }
        }
        if current
            && status == "active"
            && matches!(
                phase,
                "references" | "design" | "prototype" | "audit" | "qa" | "review"
            )
        {
            let label = match phase {
                "references" => "Selesaikan pemilihan referensi",
                "design" => "Catat hasil desain",
                "prototype" => "Catat hasil prototipe",
                "audit" => "Catat hasil pemeriksaan desain",
                "qa" => "Catat hasil pengujian sprint",
                _ => "Catat tinjauan rilis",
            };
            let invocation = Invocation::write(&["sprint", "advance", id]);
            let (detail, action) = match phase {
                "references" => (
                    "Sematkan referensi yang dipilih sebelum mengonfirmasi perpindahan ke desain.",
                    Action::Run(invocation),
                ),
                "qa" => (
                    "Jalankan pengujian sprint di luar Biner. Enter membuka formulir; hanya hasil lulus yang membawa sprint ke peninjauan.",
                    Form::command(
                        label,
                        "Catat perintah yang sudah dijalankan dan kode keluarnya, termasuk jika gagal. Contoh berkas bukti: check.log.",
                        evidence_fields(),
                        invocation,
                    ),
                ),
                _ => (
                    "Enter membuka formulir. Konfirmasi memeriksa syarat sebelum pindah tahap; tidak ada rilis yang dijalankan.",
                    Form::command(
                        label,
                        "Catat hasil yang diamati atau keputusan pemilik proyek.",
                        vec![field("Hasil", "--outcome", "")],
                        invocation,
                    ),
                ),
            };
            items.push(item(label, detail, action));
        }
        if !active_conflict && status == "active" && matches!(phase, "review" | "release") {
            items.push(item(
                "Tutup sprint secara lokal",
                "Enter membuka formulir untuk mencatat hasil akhir. Sprint ditutup hanya dengan bukti pengujian yang masih berlaku; tidak ada unggah, deploy, atau pengajuan.",
                Form::command(
                    "Tutup sprint secara lokal",
                    "Catat hasil akhir, termasuk jika tidak diterbitkan. Periksa hasil sebelum mengonfirmasi.",
                    vec![field("Hasil akhir", "--outcome", "")],
                    Invocation::write(&["sprint", "complete", id]),
                ),
            ));
        }
        if current && status == "active" && matches!(phase, "review" | "release") {
            items.push(item(
                "Kembali ke pengujian sprint",
                "Catat alasan pengujian perlu diulang. Tugas yang sudah diterima tetap diterima.",
                Form::command(
                    "Buka kembali pengujian sprint",
                    "Jelaskan mengapa pengujian perlu diulang sebelum mengonfirmasi.",
                    vec![field("Alasan", "--reason", "")],
                    Invocation::write(&["sprint", "reopen-qa", id]),
                ),
            ));
        }
        if status == "active" && !active_conflict {
            items.push(item(
                "Jeda sprint ini",
                "Konfirmasi menjeda sprint tanpa mengubah tahap, rincian tugas, atau buktinya.",
                write(&["sprint", "pause", id]),
            ));
            items.push(item(
                "Catat hambatan",
                "Enter membuka formulir. Konfirmasi menandai sprint terhambat tanpa menghapus pekerjaan.",
                Form::command(
                    "Catat hambatan sprint",
                    "Jelaskan apa yang menghalangi pekerjaan sebelum mengonfirmasi.",
                    vec![field("Hambatan", "--reason", "")],
                    Invocation::write(&["sprint", "block", id]),
                ),
            ));
        }
        if matches!(status, "active" | "paused" | "planned")
            && !active_conflict
            && let Some((index, task)) = entries(sprint, "tasks")
                .enumerate()
                .find(|(_, task)| task["status"] != "verified")
        {
            let number = format!("{:02}", index + 1);
            items.push(item(
                format!("Revisi tugas {number}"),
                format!("Ganti rincian tugas “{}” yang belum selesai. Catatan pengujian tugas ini akan dihapus; tugas yang sudah diterima tetap utuh.", str_at(task, "title")),
                Form::command("Revisi tugas yang belum selesai", "Tulis rincian pengganti secara lengkap.", vec![
                    field("Judul tugas", "--title", str_at(task, "title")),
                    field("Rincian tugas baru", "--brief", ""),
                ], Invocation::write(&["sprint", "replan", id, "--task", &number])),
            ));
        }
        items.push(item(
            "Baca rencana sprint",
            "Enter membuka tujuan, cakupan, urutan pengerjaan, dan syarat penerimaan.",
            Action::File(PathBuf::from("docs/sprints").join(id).join("SPEC.md")),
        ));
        for (index, task) in entries(sprint, "tasks").enumerate() {
            if let Some(path) = task["file"].as_str() {
                let path = if path.starts_with("docs/") {
                    PathBuf::from(path)
                } else {
                    PathBuf::from("docs/sprints").join(id).join(path)
                };
                let mut detail = task_details(task);
                detail.push_str(&format!("\nRincian tugas: {}", path.display()));
                items.push(item(
                    format!(
                        "Tugas {:02} · {} · {}",
                        index + 1,
                        str_at(task, "title"),
                        display_label(str_at(task, "status"))
                    ),
                    detail,
                    Action::File(path),
                ));
            }
        }
        if !(current && status == "active" && matches!(phase, "review" | "release"))
            && let Some(proof) = review()
        {
            items.push(proof);
        }
        if !leading_record {
            items.push(record());
        }
        let mut body = String::new();
        if active_conflict {
            body.push_str("Konflik: Pilih sprint aktif sebelum melanjutkan. Tab membuka detail.");
            append_state_details(&mut body, &self.state, false);
        } else if status == "blocked" {
            body.push_str("Selesaikan hambatan sebelum melanjutkan. Tab membuka detail.");
            if current || needs_inspection {
                append_state_details(&mut body, &self.state, false);
            }
        } else if needs_inspection {
            body.push_str("Periksa catatan sprint sebelum melanjutkan. Tab membuka detail hambatan dan bukti.");
            append_state_details(&mut body, &self.state, false);
        }
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str(&sprint_summary(sprint).0);
        if current && !needs_inspection && status != "blocked" {
            append_state_details(&mut body, &self.state, true);
        }
        append_proof(&mut body, &sprint["qa"], "Bukti pengujian sprint");
        let mut page = Page::new(format!("Sprint {id}"), body, items);
        page.json = Some(value);
        Ok(page)
    }

    fn task(&self) -> Result<Page> {
        let value = self.query(&["task", "show"])?;
        let task = &value["task"];
        let development = self.state["phase"] == "development";
        let doing = development && task["status"] == "doing";
        let warnings = state_warnings(&self.state);
        let proof = task["result"]["exit_code"].as_i64();
        let accept_ready =
            doing && self.state["action"] == "accept evidence" && proof == Some(0) && !warnings;
        let omp_first = doing
            && proof.is_none()
            && self.state["implementation_authorized"] == true
            && !warnings;
        let start_first = development && task["status"] == "todo" && !warnings;
        let verify_first = doing && proof.is_some() && !accept_ready;
        let brief = value["file"].as_str().map(|path| {
            item(
                "Baca rincian tugas",
                format!("Enter membuka rincian Markdown lengkap: {path}"),
                Action::File(path.into()),
            )
        });
        let start = || {
            item(
                "Mulai tugas",
                "Baca rincian tugas sebelum bekerja. Enter membuka konfirmasi untuk memulai tugas ini saja.",
                write(&["task", "start"]),
            )
        };
        let omp = || {
            item(
                "Siapkan instruksi untuk OMP",
                "Enter membuka konteks dan daftar bacaan. Biner tidak menjalankan OMP.",
                go(Route::Omp),
            )
        };
        let accept = || {
            item(
                "Tinjau dan terima tugas",
                "Pengujian lulus saat dicatat. Enter membuka konfirmasi; bukti dan prasyarat diperiksa kembali sebelum tugas diterima.",
                write(&["task", "accept"]),
            )
        };
        let verify = || {
            item(
                "Catat hasil pengujian",
                match proof {
                    Some(0) if !accept_ready => {
                        "Bukti belum dapat diterima. Periksa detail, ulangi pengujian di luar Biner, lalu catat hasil terbaru."
                    }
                    Some(code) if code != 0 => {
                        "Perbaiki masalah dan jalankan ulang pengujian di luar Biner. Enter membuka formulir untuk mencatat hasil terbaru."
                    }
                    _ => {
                        "Jalankan pengujian di luar Biner. Enter membuka formulir untuk mencatat perintah, bukti, hasil, dan kode keluar."
                    }
                },
                Form::command(
                    "Catat hasil pengujian tugas",
                    "Catat kode keluar sebenarnya, termasuk jika gagal. Gunakan berkas bukti yang sudah ada di folder proyek, misalnya check.log.",
                    evidence_fields(),
                    Invocation::write(&["task", "verify"]),
                ),
            )
        };
        let json = || {
            item(
                "Periksa catatan tugas",
                "Enter membuka rekaman tugas dan metadata bukti dalam JSON.",
                Action::Json,
            )
        };
        let mut items = Vec::new();
        let brief_first = !(start_first || accept_ready || verify_first || omp_first);
        if start_first {
            items.push(start());
        } else if accept_ready {
            items.push(accept());
        } else if verify_first {
            items.push(verify());
        } else if omp_first {
            items.push(omp());
        }
        let has_brief = brief.is_some();
        if let Some(brief) = brief {
            items.push(brief);
        } else if brief_first {
            items.push(json());
        }
        if development && task["status"] == "todo" && !start_first {
            items.push(start());
        }
        if doing {
            if !verify_first {
                items.push(verify());
            }
            if !accept_ready {
                items.push(Item::disabled("Tinjau dan terima tugas", match proof {
                    Some(0) => "Bukti belum dapat diterima. Periksa detail, selesaikan hambatan, lalu ulangi pengujian jika buktinya tidak lagi berlaku.",
                    Some(_) => "Pengujian terakhir gagal. Perbaiki masalah, ulangi pengujian, lalu catat hasilnya.",
                    None => "Catat hasil pengujian yang lulus dan lampirkan buktinya terlebih dahulu.",
                }));
            }
        }
        if let Some(path) = task["result"]["evidence"].as_str() {
            items.push(item(
                "Baca bukti pengujian",
                format!("Enter membuka {path}. Membaca bukti tidak menerima tugas."),
                Action::File(path.into()),
            ));
        }
        if !omp_first {
            items.push(item(
                "Konteks OMP",
                "Enter membuka daftar bacaan dan konteks tugas untuk OMP.",
                go(Route::Omp),
            ));
        }
        if has_brief || !brief_first {
            items.push(json());
        }
        let mut body = if warnings || verify_first {
            let mut text = if warnings {
                "Periksa hambatan sebelum melanjutkan. Tab membuka detail.".to_owned()
            } else if proof == Some(0) {
                "Bukti kurang: Hasil lama belum dapat diterima. Ulangi pengujian dan catat hasil terbaru.".to_owned()
            } else {
                "Gagal: Perbaiki masalah, ulangi pengujian, lalu catat hasil terbaru.".to_owned()
            };
            append_state_details(&mut text, &self.state, false);
            text.push_str("\n\n");
            text
        } else {
            String::new()
        };
        body.push_str(&task_details(task));
        append_label(&mut body, &self.state, "phase", "Tahap sprint");
        if !(warnings || verify_first) {
            append_state_details(&mut body, &self.state, true);
        }
        if let Some(brief) = value["brief"].as_str() {
            body.push_str("\n\n");
            body.push_str(brief);
        }
        let task_id = str_at(task, "file")
            .strip_prefix("tasks/")
            .and_then(|name| name.split_once('-').map(|(id, _)| id))
            .unwrap_or_else(|| str_at(&self.state, "task_id"));
        let title = format!("Tugas {task_id} · {}", str_at(task, "title"));
        let mut page = Page::new(title, body, items);
        page.json = Some(value);
        Ok(page)
    }

    pub(super) fn result_page(
        &self,
        mut invocation: Invocation,
        response: Response,
        task_context: Option<(String, String)>,
    ) -> Page {
        let command = invocation.args.first().map_or("", String::as_str);
        let subcommand = invocation.args.get(1).map_or("", String::as_str);
        let is_init = command == "init";
        let is_sprint = command == "sprint";
        let is_task = command == "task";
        let can_save_prompt = matches!(command, "discover" | "prompts");
        let task_result_can_reopen = matches!((command, subcommand), ("task", "start" | "verify"))
            && !has_option(&invocation, "--id");
        let preview = matches!(
            invocation.result,
            ResultView::Confirm { .. } | ResultView::Imported
        );
        let (title, mut text) = result_content(&invocation, &response, &self.root);
        let failed = !response.success || response.value["failed"] == true;
        let mut items = Vec::new();
        let mut copy = None;
        if !failed {
            match invocation.result {
                ResultView::Plain => {}
                ResultView::Prompt => {
                    copy = response.value["prompt"]
                        .as_str()
                        .or_else(|| response.value["text"].as_str())
                        .map(str::to_owned);
                    if copy.is_some() && can_save_prompt {
                        invocation.mutation = true;
                        invocation.revision = true;
                        invocation.result = ResultView::Plain;
                        invocation.args.retain(|arg| arg != "--save-preferences");
                        items.push(item(
                            "Simpan instruksi ke berkas",
                            "Enter membuka formulir untuk menyimpan ke berkas baru di folder proyek tanpa menimpa berkas lama.",
                            Form::command(
                                "Simpan instruksi ke berkas",
                                "Gunakan jalur relatif terhadap folder proyek. Biner memeriksa jalur dan tidak menimpa berkas.",
                                vec![field("Jalur berkas", "--output", "")],
                                invocation,
                            ),
                        ).key('s'));
                    }
                }
                ResultView::Confirm { flag, digest } => {
                    let digest = digest.map(|(key, flag)| {
                        response.value[key].as_str().map(|digest| (flag, digest))
                    });
                    let (label, detail, applicable) = plan_action(&response.value);
                    if entries(&response.value, "tables")
                        .any(|table| table["status"] == "protected")
                    {
                        let mut replace = invocation.clone();
                        replace.args.push("--replace".into());
                        items.push(item(
                            "Tinjau penggantian tabel",
                            "Lihat tabel kebutuhan yang akan diganti. Pratinjau tidak menulis berkas.",
                            Action::Run(replace),
                        ));
                    }
                    if applicable && !matches!(digest, Some(None)) {
                        invocation.args.retain(|arg| arg != "--plan");
                        invocation.args.push(flag.into());
                        if let Some(Some((flag, digest))) = digest {
                            invocation.args.extend([flag.into(), digest.into()]);
                        }
                        invocation.mutation = true;
                        // The workflow init command does not accept --revision. The page guard still checks it.
                        invocation.revision = !is_init;
                        invocation.result = ResultView::Plain;
                        items.push(item(label, detail, Action::Run(invocation)));
                    }
                }
                ResultView::Imported => {
                    let has_decision = has_option(&invocation, "--decision");
                    let has_conflict = has_option(&invocation, "--conflict");
                    let has_conflicting_file = entries(&response.value, "files")
                        .any(|file| matches!(str_at(file, "status"), "conflict" | "different"));
                    let existing = invocation.args.iter().any(|arg| arg == "--existing");
                    if (has_decision || existing)
                        && (!has_conflicting_file || has_conflict)
                        && response.value["can_apply"].as_bool() != Some(false)
                        && let Some(digest) = response.value["digest"].as_str()
                    {
                        let mut apply = invocation.clone();
                        apply
                            .args
                            .extend(["--execute".into(), "--digest".into(), digest.into()]);
                        apply.mutation = true;
                        apply.revision = true;
                        apply.result = ResultView::Plain;
                        items.push(item(
                            if existing { "Terapkan adopsi dokumen" } else { "Terapkan impor" },
                            "Konfirmasi perubahan berkas dan keputusan yang ditampilkan. Biner memeriksa sidik pratinjau sebelum menulis.",
                            Action::Run(apply),
                        ));
                    }
                    let mut fields = Vec::new();
                    if !has_decision {
                        let owner = choice(
                            "Keputusan pemilik",
                            "--decision",
                            "",
                            &["", "stop", "test", "build"],
                        );
                        fields.push(if existing { owner.optional() } else { owner });
                    }
                    if has_conflicting_file && !has_conflict {
                        fields.push(
                            choice("Konflik berkas", "--conflict", "", &["", "keep", "replace"])
                                .optional(),
                        );
                    }
                    if !has_option(&invocation, "--field-conflict")
                        && entries(&response.value, "fields")
                            .any(|field| field["status"] == "conflict")
                    {
                        fields.push(
                            choice(
                                "Konflik isian",
                                "--field-conflict",
                                "",
                                &["", "keep", "replace"],
                            )
                            .optional(),
                        );
                    }
                    if !fields.is_empty() {
                        items.push(item(
                            "Ubah pilihan dan tinjau ulang",
                            "Pilih keputusan pemilik proyek dan selesaikan konflik tujuan atau isian yang tercatat.",
                            Form::command(
                                "Tinjau pilihan impor",
                                "Pertahankan menyimpan isi yang sudah tercatat. Ganti memakai isi dari dokumen. Enter membuka pratinjau baru tanpa menulis.",
                                fields,
                                invocation,
                            ),
                        ));
                    }
                }
                ResultView::Study => {
                    let paths = entries(&response.value, "paths")
                        .filter_map(Value::as_str)
                        .map(PathBuf::from)
                        .collect::<Vec<_>>();
                    if !paths.is_empty() {
                        items.push(item(
                            "Buka perbandingan pada ukuran target",
                            "Buka gambar lokal sebelum dan sesudah di penampil sistem. Tidak ada penilaian yang dicatat.",
                            Action::Viewer(paths),
                        ).key('p'));
                    }
                }
                ResultView::PromptLibrary => {
                    items.push(
                        item(
                            "Edit pustaka instruksi yang diekspor",
                            "Jeda tampilan Biner dan buka berkas pustaka di editor.",
                            Action::Edit("docs/prompts/LIBRARY.json".into()),
                        )
                        .key('e'),
                    );
                }
            }
        }
        let initialized = !failed && is_init && response.value["applied"] == true;
        if initialized {
            items.push(item(
                "Rencanakan sprint pertama",
                "Enter membuka Semua sprint. Buat rencana untuk satu tujuan sebelum memulai.",
                go(Route::Sprints),
            ));
        }
        if is_sprint && let Some(id) = response.value["sprint"]["id"].as_str() {
            let (label, detail) = match response.value["sprint"]["status"].as_str() {
                Some("completed") => (
                    "Tinjau hasil dan rencanakan sprint lanjutan",
                    "Enter membuka hasil sprint. Tekan N di sprint yang sudah selesai untuk membuat rencana lanjutan.",
                ),
                Some("planned") => (
                    "Buka sprint",
                    "Enter membuka sprint yang baru disimpan. Memulai sprint perlu konfirmasi terpisah.",
                ),
                _ => (
                    "Buka sprint",
                    "Enter membuka tahap yang tercatat dan tindakan yang tersedia.",
                ),
            };
            items.push(item(label, detail, go(Route::Sprint(id.into()))));
        } else if is_task
            && (response.value["task"].is_object() || response.value["result"].is_object())
            && let Some((sprint_id, task_id)) = task_context
        {
            if task_result_can_reopen
                && self.state["project_state"] == "active"
                && self.state["phase"] == "development"
                && self.state["sprint_id"] == sprint_id.as_str()
                && self.state["task_id"] == task_id.as_str()
                && self.state["task_status"] == "doing"
                && response.value["task"]["status"] == "doing"
            {
                let detail = if response.value["failed"] == true {
                    "Enter membuka tugas. Perbaiki masalah, ulangi pengujian, lalu catat hasil terbaru."
                } else {
                    "Enter membuka rincian tugas dan tindakan yang tersedia."
                };
                items.push(item("Buka tugas", detail, go(Route::Task)));
            } else {
                items.push(item(
                    "Buka sprint",
                    "Enter membuka tahap yang tercatat dan tindakan yang tersedia.",
                    go(Route::Sprint(sprint_id)),
                ));
            }
        }
        if preview && !items.is_empty() {
            text.insert_str(
                0,
                "Periksa perubahan di bawah ini. Tekan Tab untuk membuka tindakan.\n\n",
            );
        }
        let mut page = Page::new(title, text, items);
        page.failed = failed;
        page.json = Some(response.value);
        page.copy = copy;
        page.guard = Some(self.guard());
        page.compact_details = page.items.is_empty() || !(initialized || is_sprint || is_task);
        page
    }
}

fn import_item() -> Item {
    item(
        "Tinjau impor HANDOFF.md",
        "Periksa berkas tujuan, isian, dan konflik sebelum mencatat keputusan STOP, TEST, atau BUILD.",
        Form::command(
            "Tinjau impor HANDOFF.md",
            "Masukkan jalur Markdown relatif terhadap folder proyek. Enter membuka pratinjau tanpa menjalankan perintah di dalam dokumen.",
            vec![field("Jalur berkas Markdown", "", "HANDOFF.md")],
            Invocation::read(&["import"]).result(ResultView::Imported),
        ),
    )
}

fn evidence_fields() -> Vec<Field> {
    vec![
        field("Perintah yang dijalankan", "--command", ""),
        field("Jalur berkas bukti", "--evidence", ""),
        field("Hasil yang diamati", "--outcome", ""),
        field("Kode keluar sebenarnya", "--exit-code", ""),
    ]
}

fn has_option(invocation: &Invocation, flag: &str) -> bool {
    invocation.args.iter().any(|arg| {
        arg == flag
            || arg
                .strip_prefix(flag)
                .is_some_and(|value| value.starts_with('='))
    })
}

fn append_text(body: &mut String, value: &Value, key: &str, label: &str) {
    use std::fmt::Write as _;
    if let Some(text) = value[key].as_str().filter(|text| !text.is_empty()) {
        let _ = write!(body, "\n{label}: {text}");
    }
}

fn append_values(body: &mut String, value: &Value, key: &str, label: &str) {
    use std::fmt::Write as _;
    for text in entries(value, key).filter_map(Value::as_str) {
        let _ = write!(body, "\n{label}: {text}");
    }
}

fn append_label(body: &mut String, value: &Value, key: &str, label: &str) {
    use std::fmt::Write as _;
    if let Some(token) = value[key].as_str().filter(|token| !token.is_empty()) {
        let _ = write!(body, "\n{label}: {}", display_label(token));
    }
}

fn state_warnings(state: &Value) -> bool {
    state["blocked"] == true
        || entries(state, "blockers").next().is_some()
        || entries(state, "evidence_gaps").next().is_some()
}

fn append_state_details(body: &mut String, state: &Value, show_next: bool) {
    use std::fmt::Write as _;
    append_values(body, state, "blockers", "Hambatan: Detail teknis");
    append_values(body, state, "evidence_gaps", "Bukti kurang: Detail teknis");
    if show_next && let Some(label) = next_label(str_at(state, "action")) {
        let _ = write!(body, "\nSaat ini: {label}");
    } else {
        append_text(body, state, "action", "Detail teknis: tindakan resolver");
    }
    append_text(body, state, "invocation", "Detail teknis: perintah");
}

fn append_proof(body: &mut String, proof: &Value, label: &str) {
    use std::fmt::Write as _;
    if let Some(code) = proof["exit_code"].as_i64() {
        let (label, status) = if code == 0 {
            (label, "Lulus saat dicatat")
        } else {
            ("Gagal", label)
        };
        let _ = write!(body, "\n{label}: {status} (kode keluar {code})");
        append_text(body, proof, "command", "Perintah");
        append_text(body, proof, "evidence", "Berkas bukti");
        append_text(body, proof, "outcome", "Hasil yang diamati");
    }
}

fn sprint_summary(sprint: &Value) -> (String, usize, usize) {
    use std::fmt::Write as _;
    let tasks = entries(sprint, "tasks");
    let mut total = 0;
    let mut accepted = 0;
    let mut next = None;
    for task in tasks {
        total += 1;
        if task["status"] == "verified" {
            accepted += 1;
        } else if next.is_none() {
            next = Some((total, str_at(task, "title")));
        }
    }
    let mut body = format!(
        "Status: {} · Tahap: {}\nPlatform: {} · {accepted}/{total} tugas diterima",
        display_label(str_at(sprint, "status")),
        display_label(str_at(sprint, "phase")),
        display_label(str_at(sprint, "platform"))
    );
    append_label(&mut body, sprint, "kind", "Jenis sprint");
    if let Some((index, title)) = next {
        let _ = write!(body, "\nTugas {index:02} · {title}");
    }
    if sprint["status"] == "blocked"
        && let Some(reason) = entries(sprint, "history").last().and_then(Value::as_str)
    {
        let _ = write!(body, "\nHambatan: {reason}");
    }
    append_text(&mut body, sprint, "outcome", "Hasil akhir");
    if sprint["status"] == "completed" {
        body.push_str("\nMenutup sprint tidak berarti hasilnya diterbitkan.");
    }
    (body, accepted, total)
}

fn task_details(task: &Value) -> String {
    use std::fmt::Write as _;
    let mut body = format!("Status: {}", display_label(str_at(task, "status")));
    append_label(&mut body, task, "kind", "Jenis tugas");
    let dependencies = entries(task, "depends_on")
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    if !dependencies.is_empty() {
        let _ = write!(body, "\nMemerlukan tugas: {}", dependencies.join(", "));
    }
    if task["result"].is_object() {
        append_proof(&mut body, &task["result"], "Pengujian tugas");
    } else if task["evidence"].is_string() {
        append_text(
            &mut body,
            task,
            "evidence",
            "Bukti berupa catatan (tanpa perintah pengujian)",
        );
    } else {
        body.push_str("\nBelum ada pengujian yang dicatat.");
    }
    body
}

fn plan_action(value: &Value) -> (&'static str, &'static str, bool) {
    if value["diff"].is_array() {
        (
            "Terapkan perubahan preset",
            "Konfirmasi perubahan aturan sesuai sidik pratinjau. Aturan wajib proyek tetap terlindungi.",
            value["conflict"] != true && entries(value, "diff").next().is_some(),
        )
    } else if value["tables"].is_array() {
        (
            "Tulis tabel kebutuhan",
            "Buat atau ganti hanya tabel yang tercantum. Pengaturan proyek dan alat yang terpasang tidak berubah.",
            entries(value, "tables")
                .any(|table| matches!(str_at(table, "status"), "create" | "replace")),
        )
    } else if value["previous"].is_string() && value["target"].is_string() {
        (
            "Ubah penyimpanan referensi",
            "Ubah pengaturan proyek tanpa memindahkan berkas asli, referensi yang disematkan, atau cache.",
            value["changed"] == true,
        )
    } else if value["changes"].is_array() && value["source"].is_string() {
        (
            "Terapkan migrasi",
            "Buat berkas dari sumber yang dipilih. Biner memeriksa ulang sidik pratinjau dan konflik tujuan.",
            value["blocked"] != true,
        )
    } else if value["root"].is_string() && value["files"].is_array() {
        (
            "Buat berkas proyek",
            "Buat hanya berkas yang belum ada dan tercantum di pratinjau. Dokumen lama tidak ditimpa.",
            entries(value, "files").next().is_some(),
        )
    } else if value["entries"].is_array() {
        (
            "Pulihkan perubahan yang terhenti",
            "Lanjutkan perubahan yang tercantum setelah memeriksa sidik pratinjau dan perubahan dari luar Biner.",
            true,
        )
    } else {
        (
            "Terapkan rencana",
            "Konfirmasi perubahan yang ditampilkan. Kembali tanpa mengonfirmasi tidak menerapkan rencana.",
            true,
        )
    }
}

fn result_content(invocation: &Invocation, response: &Response, root: &Path) -> (String, String) {
    use std::fmt::Write as _;
    let value = &response.value;
    let mut args = invocation.args.iter().map(String::as_str);
    let command = args.next().unwrap_or("action");
    let subcommand = args.next().unwrap_or("");
    let target = root.display();
    match (command, subcommand) {
        ("discover", "--setup") if value["tables"].is_array() => {
            let applied = value["applied"] == true;
            let mut body = format!(
                "Folder proyek: {target}\nPlatform: {} · Preset: {}\n\nTabel kebutuhan",
                display_label(str_at(value, "platform")),
                str_at(value, "preset"),
            );
            for table in entries(value, "tables") {
                let status = match str_at(table, "status") {
                    "protected" => "Pertahankan",
                    token => change_label(token, applied),
                };
                let _ = write!(body, "\n{status} · {}", str_at(table, "path"));
            }
            if entries(value, "requirements").next().is_some() {
                body.push_str("\n\nKebutuhan terpilih");
            }
            for row in entries(value, "requirements") {
                let _ = write!(
                    body,
                    "\n{} · {} · {} — {}\n  Detail teknis: {}. {}",
                    str_at(row, "table"),
                    str_at(row, "target"),
                    str_at(row, "name"),
                    str_at(row, "detail"),
                    str_at(row, "installed"),
                    str_at(row, "check"),
                );
            }
            body.push_str("\n\nTidak ada alat yang dipasang atau akses penyedia yang diperiksa.");
            append_text(&mut body, value, "next", "Detail teknis");
            (
                if applied {
                    "Kebutuhan dikonfirmasi"
                } else {
                    "Pratinjau · Kebutuhan proyek"
                }
                .into(),
                body,
            )
        }
        ("import", _) if value["files"].is_array() => import_result(value, root),
        ("workspace", "migrate") if value["changes"].is_array() => {
            let applied = value["applied"] == true;
            let blocked = value["blocked"] == true;
            let prefix = if blocked {
                "Konflik: Kembali dan pilih ID sprint lain atau bereskan berkas tujuan sebelum membuka pratinjau lagi.\n\n"
            } else {
                ""
            };
            let mut body = format!(
                "{prefix}Folder proyek: {target}\nRencana lama: {}",
                str_at(value, "source")
            );
            append_values(
                &mut body,
                value,
                "conflicts",
                "Konflik: Berkas tujuan sudah ada",
            );
            append_values(&mut body, value, "briefs", "Rincian tugas sumber");
            for change in entries(value, "changes") {
                append_text(
                    &mut body,
                    change,
                    "file",
                    if applied && !blocked {
                        "Dibuat"
                    } else {
                        "Berkas usulan"
                    },
                );
            }
            append_text(&mut body, value, "approval_digest", "Sidik persetujuan");
            let title = if blocked {
                "Migrasi terhambat"
            } else if applied {
                "Migrasi diterapkan"
            } else {
                "Pratinjau · Migrasi proyek lama"
            };
            (title.into(), body)
        }
        ("workspace", "recover") if value["entries"].is_array() => {
            let applied = value["applied"] == true;
            let mut body = format!("Folder proyek: {target}\nPerubahan yang terhenti");
            for entry in entries(value, "entries") {
                let operation = if entry["after"].is_null() {
                    "remove"
                } else if entry["before"].is_null() {
                    "create"
                } else {
                    "replace"
                };
                let _ = write!(
                    body,
                    "\n{} · {}",
                    change_label(operation, applied),
                    str_at(entry, "path")
                );
            }
            append_text(&mut body, value, "approval_digest", "Sidik persetujuan");
            (
                if applied {
                    "Pemulihan selesai"
                } else {
                    "Pratinjau · Pemulihan"
                }
                .into(),
                body,
            )
        }
        ("rules", "preset") if value["diff"].is_array() => preset_result(value, root),
        ("refs", "storage") if value["changed"].is_boolean() => {
            let mut body = format!(
                "Folder proyek: {target}\n{} → {}",
                display_label(str_at(value, "previous")),
                display_label(str_at(value, "target"))
            );
            append_text(&mut body, value, "prefix", "Prefiks R2");
            body.push_str("\nBerkas asli, referensi yang disematkan, dan cache tetap di tempatnya. Tidak ada data yang dipindahkan.");
            let title = if value["changed"] == false {
                "Penyimpanan tidak berubah"
            } else if value["executed"] == true {
                "Pengaturan penyimpanan diubah"
            } else {
                "Pratinjau · Penyimpanan referensi"
            };
            (title.into(), body)
        }
        ("refs", "preview") if value["images"].is_array() => reference_result(value),
        ("quality", "show" | "preflight") if value["surfaces"].is_array() => {
            let preflight = subcommand == "preflight";
            let title = match (preflight, response.success) {
                (true, true) if value["failed"] != true => "Pemeriksaan awal kualitas",
                (true, _) => "Pemeriksaan awal kualitas perlu ditinjau",
                _ => "Status penilaian kualitas",
            };
            (title.into(), quality_result(value, preflight))
        }
        ("sprint", _) if value["sprint"].is_object() => {
            let sprint = &value["sprint"];
            let phase = str_at(sprint, "phase");
            let id = str_at(sprint, "id");
            let (title, guidance) = if value["failed"] == true {
                (
                    format!("Pengujian sprint gagal · {id}"),
                    "Gagal: Bukti sudah dicatat. Perbaiki masalah, ulangi pengujian, lalu catat hasil terbaru.",
                )
            } else {
                match (subcommand, phase) {
                    ("new", _) => (
                        format!("Sprint direncanakan · {id}"),
                        "Rencana disimpan. Sprint belum dimulai.",
                    ),
                    ("complete", _) => (
                        format!("Sprint ditutup · {id}"),
                        "Tinjau hasil akhir. Buka sprint dan tekan N untuk merencanakan sprint lanjutan.",
                    ),
                    ("advance", "review") => (
                        format!("Pengujian sprint lulus · {id}"),
                        "Buka sprint untuk meninjau bukti. Hasil belum diterbitkan.",
                    ),
                    _ => (format!("Sprint {id} · {}", display_label(phase)), ""),
                }
            };
            let mut body = guidance.to_owned();
            if !body.is_empty() {
                body.push_str("\n\n");
            }
            body.push_str(&sprint_summary(sprint).0);
            append_proof(&mut body, &sprint["qa"], "Bukti pengujian sprint");
            (title, body)
        }
        ("task", _) if value["task"].is_object() => {
            let task = &value["task"];
            let (title, guidance) = if value["failed"] == true {
                (
                    "Pengujian tugas gagal",
                    "Gagal: Bukti sudah dicatat. Perbaiki masalah, ulangi pengujian, lalu catat hasil terbaru sebelum menerima tugas.",
                )
            } else {
                match subcommand {
                    "start" => (
                        "Tugas dimulai",
                        "Baca rincian tugas sebelum bekerja. Pengujian dijalankan di luar Biner.",
                    ),
                    "verify" if task["status"] == "verified" => (
                        "Hasil pengujian dicatat",
                        "Bukti untuk tugas yang sudah diterima diperbarui. Buka sprint untuk melihat tahapnya.",
                    ),
                    "verify" => (
                        "Hasil pengujian dicatat",
                        "Tugas belum diterima. Tinjau bukti dan konfirmasi penerimaan secara terpisah.",
                    ),
                    "accept" => (
                        "Tugas diterima",
                        "Buka sprint untuk melihat langkah berikutnya.",
                    ),
                    _ => ("Hasil tugas", ""),
                }
            };
            let mut body = guidance.to_owned();
            if !body.is_empty() {
                body.push_str("\n\n");
            }
            body.push_str(&task_details(task));
            append_label(&mut body, value, "phase", "Tahap sprint");
            (format!("{title} · {}", str_at(task, "title")), body)
        }
        ("task", "verify") if value["blocked"] == true && value["result"].is_object() => {
            let mut body = "Gagal: Regresi dicatat. Selesaikan perbaikan yang terkait dan ulangi pengujian sprint sebelum rilis.".to_owned();
            append_proof(&mut body, &value["result"], "Pengujian tugas");
            append_text(&mut body, value, "text", "Detail teknis");
            ("Regresi tercatat".into(), body)
        }
        ("init", _) if value["files"].is_array() => {
            let applied = value["applied"] == true;
            let mut body = format!("Folder proyek: {target}");
            append_label(&mut body, value, "platform", "Platform");
            if entries(value, "files").next().is_none() {
                body.push_str("\nSemua berkas alur kerja sudah ada.");
            } else {
                append_values(
                    &mut body,
                    value,
                    "files",
                    if applied { "Dibuat" } else { "Buat" },
                );
            }
            body.push_str("\nDokumen yang sudah ada tidak ditimpa.");
            (
                if applied {
                    "Proyek disiapkan"
                } else {
                    "Pratinjau · Persiapan proyek"
                }
                .into(),
                body,
            )
        }
        _ if response.success && value["failed"] != true => {
            let (title, guidance) = if matches!(invocation.result, ResultView::PromptLibrary) {
                (
                    "Pustaka instruksi diekspor",
                    "Edit berkas ekspor jika perlu.",
                )
            } else if matches!(invocation.result, ResultView::Prompt)
                && (value["prompt"].is_string() || value["text"].is_string())
            {
                let guidance = if matches!(command, "discover" | "prompts") {
                    "Tekan C untuk menyalin instruksi atau S untuk menyimpannya ke berkas baru. Biner tidak menjalankan OMP."
                } else {
                    "Tekan C untuk menyalin teks."
                };
                ("Instruksi siap", guidance)
            } else if matches!(command, "discover" | "prompts")
                && has_option(invocation, "--output")
            {
                ("Instruksi disimpan", "")
            } else if value["preferences_saved"] == true {
                (
                    "Preferensi riset disimpan",
                    "Preferensi disimpan ke docs/discovery/PREFERENCES.json.",
                )
            } else {
                ("Hasil perintah", "")
            };
            let mut body = guidance.to_owned();
            if value["preferences_saved"] == true && title == "Instruksi siap" {
                body.push_str("\nPreferensi riset disimpan ke docs/discovery/PREFERENCES.json.");
            }
            append_text(&mut body, value, "output", "Berkas keluaran");
            if !body.is_empty() {
                body.push_str("\n\n");
            }
            if !matches!(invocation.result, ResultView::Prompt) && !value["prompt"].is_string() {
                body.push_str("Detail teknis:\n");
            }
            body.push_str(&response.message());
            (title.into(), body)
        }
        _ => {
            let missing_inputs = entries(value, "missing_inputs").next().is_some();
            let (title, mut body) = if missing_inputs {
                (
                    format!("Instruksi belum tersedia · {}", str_at(value, "id")),
                    "Kembali untuk melengkapi isian atau memulihkan berkas yang diperlukan."
                        .to_owned(),
                )
            } else {
                (
                    format!("Perintah gagal · {command} ({})", response.status),
                    format!(
                        "Kembali untuk memeriksa isian atau kondisi proyek sebelum mencoba lagi.\nFolder proyek: {target}"
                    ),
                )
            };
            let message = response.message();
            append_values(&mut body, value, "missing_inputs", "Isian kurang");
            for blocker in entries(value, "blockers").filter_map(Value::as_str) {
                if !message.contains(blocker) {
                    let _ = write!(body, "\nHambatan: Detail teknis: {blocker}");
                }
            }
            append_values(
                &mut body,
                value,
                "evidence_gaps",
                "Bukti kurang: Detail teknis",
            );
            body.push_str("\n\nDetail teknis:\n");
            body.push_str(&message);
            (title, body)
        }
    }
}

fn change_label(operation: &str, applied: bool) -> &str {
    match (operation, applied) {
        ("create", true) => "Dibuat",
        ("replace", true) => "Diganti",
        ("record", true) => "Dicatat",
        ("add", true) => "Ditambahkan",
        ("update", true) => "Diperbarui",
        ("remove", true) => "Dihapus",
        ("create", false) => "Buat",
        ("replace", false) => "Ganti",
        ("record", false) => "Catat",
        ("add", false) => "Tambahkan",
        ("update", false) => "Perbarui",
        ("remove", false) => "Hapus",
        ("unchanged", _) => "Tidak berubah",
        ("keep", _) => "Pertahankan",
        ("conflict", _) => "Konflik",
        ("different", _) => "Berbeda",
        (other, _) => other,
    }
}

fn import_result(value: &Value, root: &Path) -> (String, String) {
    use std::fmt::Write as _;
    let applied = value["applied"] == true;
    let mut body = if value["can_apply"] == false {
        format!(
            "Selesaikan konflik atau lengkapi keputusan sebelum menerapkan.\nFolder proyek: {}",
            root.display()
        )
    } else {
        format!("Folder proyek: {}", root.display())
    };
    for (key, label) in [
        (
            "declared_decision",
            "Usulan dalam dokumen (belum disetujui)",
        ),
        ("decision", "Keputusan pemilik proyek"),
    ] {
        if let Some(decision) = value[key].as_str() {
            let _ = write!(body, "\n{label}: {}", choice_label("--decision", decision));
        }
    }
    append_values(&mut body, value, "blockers", "Hambatan: Detail teknis");
    if entries(value, "files").next().is_some() {
        body.push_str("\n\nBerkas");
    }
    for file in entries(value, "files") {
        let destination = str_at(file, "destination");
        let source = str_at(file, "source");
        let _ = write!(
            body,
            "\n{} · {destination}",
            change_label(str_at(file, "status"), applied)
        );
        if source != destination {
            let _ = write!(body, " ← {source}");
        }
    }
    if entries(value, "fields").next().is_some() {
        body.push_str("\n\nIsian keputusan");
    }
    for field in entries(value, "fields") {
        let _ = write!(
            body,
            "\n{} · {}",
            change_label(str_at(field, "status"), applied),
            str_at(field, "field")
        );
        append_text(&mut body, &field["values"], "recorded", "  Tercatat");
        append_text(&mut body, &field["values"], "incoming", "  Dari dokumen");
    }
    if !applied {
        body.push_str(
            "\n\nPenerapan dapat memperbarui docs/discovery/DECISIONS.json dan berkas tujuan yang tercantum.",
        );
    }
    body.push_str(match str_at(value, "decision") {
        "STOP" => "\nSimpan hasil riset. Keputusan ini tidak mengizinkan persiapan proyek.",
        "TEST" => "\nLakukan uji sederhana dan catat bukti baru beserta tanggal sebelum meninjau keputusan lagi.",
        "BUILD" => "\nTinjau keputusan yang belum diisi, lalu siapkan proyek. Keputusan ini belum mengizinkan pengerjaan.",
        _ => "\nDokumen dapat digunakan dalam alur yang ada tanpa menganggap keputusan riset sudah diambil.",
    });
    append_text(&mut body, value, "next", "Detail teknis");
    append_values(&mut body, value, "open_fields", "Keputusan belum diisi");
    append_text(&mut body, value, "digest", "Sidik pratinjau");
    (
        if applied {
            "Impor dikonfirmasi"
        } else {
            "Pratinjau · Impor dokumen"
        }
        .into(),
        body,
    )
}

fn preset_result(value: &Value, root: &Path) -> (String, String) {
    use std::fmt::Write as _;
    let name = str_at(value, "name");
    let applied = value["applied"] == true;
    let mut body = format!("Folder proyek: {}\nPreset: {name}", root.display());
    if value["conflict"] == true {
        body.push_str("\nKonflik: Aturan wajib berbeda. Pratinjau ini tidak dapat diterapkan.");
    } else if entries(value, "diff").next().is_none() {
        body.push_str("\nTidak ada perubahan yang diperlukan.");
    }
    for change in entries(value, "diff") {
        let _ = write!(
            body,
            "\n\n{} · {}",
            change_label(str_at(change, "operation"), applied),
            str_at(change, "id")
        );
        append_text(&mut body, change, "reason", "Detail teknis");
        for (label, path, state, scope) in [
            ("Sebelum", "before_path", "before_enabled", "before_scope"),
            ("Sesudah", "after_path", "after_enabled", "after_scope"),
        ] {
            if let Some(path) = change[path].as_str() {
                let enabled = if change[state] == true {
                    "Aktif"
                } else {
                    "Nonaktif"
                };
                let scope = &change[scope];
                let tasks = entries(scope, "task_kinds")
                    .filter_map(Value::as_str)
                    .map(display_label);
                let _ = write!(
                    body,
                    "\n{label}: {path} · {enabled} · {}",
                    display_label(str_at(scope, "platform"))
                );
                for (i, kind) in tasks.enumerate() {
                    let _ = write!(body, "{}{kind}", if i == 0 { " · " } else { ", " });
                }
                if scope["mandatory"] == true {
                    body.push_str(" · Wajib");
                }
                append_values(&mut body, scope, "capabilities", "  Kemampuan");
            } else {
                let _ = write!(body, "\n{label}: Tidak ada");
            }
        }
        if change["source_changed"] == true && change["before_path"].is_string() {
            body.push_str("\nIsi Markdown atau cakupan berbeda.");
        }
    }
    append_text(&mut body, value, "approval_digest", "Sidik persetujuan");
    let title = if applied {
        "Preset diterapkan"
    } else {
        "Pratinjau · Perubahan preset"
    };
    (title.into(), body)
}

fn reference_result(value: &Value) -> (String, String) {
    use std::fmt::Write as _;
    let mut body = if value["opened"] == true {
        "Galeri luring dibuka. Jalur berkas lokal:".to_owned()
    } else if entries(value, "images").next().is_some() {
        "Jalur berkas lokal yang sudah diperiksa:".to_owned()
    } else if entries(value, "unavailable").next().is_some() {
        "Gambar yang diminta tidak tersedia secara luring.".to_owned()
    } else {
        "Belum ada referensi yang dipilih. Pilih referensi atau arah desain untuk permukaan visual saat ini.".to_owned()
    };
    for image in entries(value, "images") {
        let _ = write!(
            body,
            "\n{} v{} · {}",
            str_at(image, "id"),
            image["version"],
            str_at(image, "path")
        );
    }
    if entries(value, "unavailable").next().is_some() {
        body.push_str(
            "\nKembalikan berkas asli ke cache atau sinkronkan versi yang bermasalah, lalu coba lagi.",
        );
    }
    for image in entries(value, "unavailable") {
        let id = str_at(image, "id");
        let version = image["version"]
            .as_u64()
            .map_or_else(String::new, |v| format!(" v{v}"));
        let _ = write!(
            body,
            "\nTidak tersedia · {id}{version}\nDetail teknis: {}",
            str_at(image, "reason")
        );
    }
    if value["viewer_error"].is_string() {
        body.push_str("\nGaleri tidak dapat dibuka. Gunakan jalur berkas lokal di atas.");
        append_text(&mut body, value, "viewer_error", "Detail teknis");
    }
    let title = if value["failed"] == true {
        "Pratinjau referensi perlu ditinjau"
    } else {
        "Pratinjau referensi"
    };
    (title.into(), body)
}

fn quality_label(token: &str) -> &str {
    match token {
        "pass" => "Lulus",
        "fail" => "Gagal",
        "pending" => "Belum dinilai",
        "exclude" | "excluded" => "Dikecualikan",
        other => other,
    }
}

fn quality_result(value: &Value, preflight: bool) -> String {
    use std::fmt::Write as _;
    let mut body = if preflight {
        "Pemeriksaan ini hanya memeriksa kesiapan bukti. Tidak ada penilaian pemilik proyek yang dicatat.".to_owned()
    } else {
        "Penilaian saat ini dan riwayat tinjauan yang tercatat.".to_owned()
    };
    for surface in entries(value, "surfaces") {
        let _ = write!(
            body,
            "\n\n{} · {}\nDetail teknis: {}",
            str_at(surface, "title"),
            quality_label(str_at(surface, "status")),
            str_at(surface, "reason")
        );
        for variant in entries(surface, "variants") {
            if let Some(id) = variant["id"].as_str() {
                let _ = write!(
                    body,
                    "\n  {id} · {}\n  Detail teknis: {}",
                    quality_label(str_at(variant, "status")),
                    str_at(variant, "reason")
                );
            }
            let target = &variant["target"]["input"];
            append_text(&mut body, target, "source", "  Sumber");
            if let [width, height] = target["size"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
                let _ = write!(body, "\n  Ukuran: {width} × {height}");
            }
            append_text(&mut body, target, "locale", "  Lokal");
            append_text(&mut body, target, "figma_revision", "  Revisi Figma");
            append_text(&mut body, &target["build"], "id", "  ID build");
            append_text(&mut body, &target["apple"], "device", "  Perangkat");
            for file in entries(&variant["target"], "files") {
                append_text(&mut body, file, "path", "  Bukti");
            }
        }
        if !preflight {
            if entries(surface, "history").next().is_none() {
                body.push_str("\n  Belum ada penilaian yang dicatat.");
            }
            for review in surface["history"].as_array().into_iter().flatten().rev() {
                let kind = if review["practice"] == true {
                    "Latihan"
                } else {
                    "Penilaian pemilik proyek"
                };
                let _ = write!(
                    body,
                    "\n  {kind} · {} · {}",
                    quality_label(str_at(review, "decision")),
                    str_at(review, "reviewer")
                );
                append_text(&mut body, review, "variant", "  Varian");
                append_text(&mut body, &review["evidence"], "path", "  Bukti");
                append_text(&mut body, review, "note", "  Catatan");
            }
        }
    }
    body
}
