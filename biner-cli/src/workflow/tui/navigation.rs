use super::*;

pub(super) enum Overlay {
    Palette(Palette),
    Help {
        body: String,
        scroll: usize,
    },
    Confirm {
        title: String,
        body: String,
        action: Action,
        apply: bool,
        scroll: usize,
    },
}

impl Overlay {
    pub(super) fn confirm(title: &str, body: String, action: Action) -> Self {
        Self::Confirm {
            title: title.into(),
            body,
            action,
            apply: false,
            scroll: 0,
        }
    }
}

pub(super) struct Palette {
    pub(super) search: Box<Form>,
    pub(super) items: Vec<Item>,
    pub(super) matches: Vec<usize>,
    pub(super) selected: usize,
    keywords: Vec<String>,
}

impl Palette {
    fn new(items: Vec<Item>) -> Self {
        let keywords = items.iter().map(Item::keywords).collect();
        let mut palette = Self {
            search: Form::new(
                "Cari tindakan",
                "",
                vec![Field::text("Cari", "", "")],
                FormTarget::Search,
            ),
            items,
            keywords,
            matches: Vec::new(),
            selected: 0,
        };
        palette.filter();
        palette
    }

    fn filter(&mut self) {
        let previous = self.matches.get(self.selected).copied();
        let query = self.search.fields[0].value.to_lowercase();
        self.matches.clear();
        self.matches
            .extend(self.keywords.iter().enumerate().filter_map(|(i, text)| {
                query
                    .split_whitespace()
                    .all(|word| text.contains(word))
                    .then_some(i)
            }));
        self.selected = self
            .matches
            .iter()
            .position(|&i| Some(i) == previous && self.items[i].action.is_some())
            .or_else(|| {
                self.matches
                    .iter()
                    .position(|&i| self.items[i].action.is_some())
            })
            .unwrap_or(0);
    }

    pub(super) fn current(&self) -> Option<&Item> {
        self.matches.get(self.selected).map(|&i| &self.items[i])
    }
}

impl Item {
    pub(super) fn shortcut(&self) -> String {
        match self.key {
            Some(' ') => "Spasi".into(),
            Some('\x12') => "Ctrl+R".into(),
            Some(k) => k.to_ascii_uppercase().to_string(),
            None => String::new(),
        }
    }

    fn keywords(&self) -> String {
        let mut words = format!(
            "biner {} {} {}",
            self.aliases,
            self.label.to_lowercase(),
            self.shortcut().to_lowercase()
        );
        let aliases = match &self.action {
            Some(Action::Open(route)) => match route {
                Route::Discovery => "discover idea research ide masalah riset",
                Route::Research => "research hasil riset handoff import decision keputusan",
                Route::Prompts => "prompts pustaka instruksi",
                Route::Files => "workspace inspect recover root files berkas proyek pemulihan",
                Route::Setup => "init import adopt setup migrate proyek adopsi persiapan",
                Route::Sprints => {
                    "sprint list new history planning iteration progress semua sprint riwayat rencana"
                }
                Route::Sprint(_) => "sprint show tugas",
                Route::SprintTasks(_) | Route::SprintTask(_, _) => "sprint task brief tasks tugas",
                Route::Task => "task show brief tugas",
                Route::Gallery(_) | Route::GalleryUse(_) | Route::GalleryReview => {
                    "refs gallery gambar referensi r2"
                }
                Route::Scope(_, _) => "sprint surfaces bagian visual",
                Route::References(_) | Route::Reference(_) => {
                    "refs list images storage referensi gambar"
                }
                Route::Rules(_) | Route::Rule(_, _) | Route::Presets => "rules list preset aturan",
                Route::Omp => "rules resolve handoff prompt omp instruksi",
                Route::Standards | Route::Standard(_) => {
                    "quality review qa standards standar visual"
                }
                Route::Design => "design brief figma desain",
                Route::Learn => {
                    "learn tutorial guide beginner basics getting started walkthrough panduan"
                }
                Route::Map => "phases workflow map guide roadmap stages steps peta alur",
                Route::Home => "home beranda",
            },
            Some(Action::Form(form)) => match &form.target {
                FormTarget::Directory => "directory path project folder cd proyek ganti",
                FormTarget::Run(cmd)
                | FormTarget::Discovery(cmd)
                | FormTarget::ConfirmExact {
                    invocation: cmd, ..
                } => {
                    words.push(' ');
                    words.push_str(&cmd.args.join(" ").to_lowercase());
                    ""
                }
                _ => "filter search saring cari",
            },
            Some(Action::Run(cmd)) => {
                words.push(' ');
                words.push_str(&cmd.args.join(" ").to_lowercase());
                ""
            }
            Some(Action::Refresh) => "reload refresh muat ulang",
            Some(Action::Copy) => "copy",
            _ => "",
        };
        words.push(' ');
        words.push_str(aliases);
        words
    }
}

impl App {
    // The focused route owns its keys (notably / in the two libraries).
    fn commands(&self) -> impl Iterator<Item = &Item> {
        let page = self.current();
        let home = &self.pages[0];
        page.items
            .iter()
            .chain(&page.more)
            .chain(
                (self.pages.len() > 1)
                    .then_some(&home.items)
                    .into_iter()
                    .flatten(),
            )
            .chain(
                (self.pages.len() > 1)
                    .then_some(&home.more)
                    .into_iter()
                    .flatten(),
            )
    }

    fn contextual(&self) -> impl Iterator<Item = Item> {
        let page = self.current();
        [
            page.copy.is_some().then(|| {
                Item::new(
                    "Salin teks",
                    "Salin teks yang tersedia di halaman ini.",
                    Action::Copy,
                )
                .key('c')
            }),
            page.json.is_some().then(|| {
                Item::new("Tampilkan JSON", "Periksa tanggapan lengkap.", Action::Json).key('j')
            }),
            (self.pages.len() > 1).then(|| {
                Item::new("Beranda", "Kembali ke Beranda.", Action::Open(Route::Home)).key('h')
            }),
        ]
        .into_iter()
        .flatten()
    }

    fn menu(&self) -> Vec<Item> {
        let mut keys = std::collections::HashSet::new();
        self.commands()
            .cloned()
            .chain(self.contextual())
            .filter(|i| i.key.is_none_or(|k| keys.insert(k)))
            .collect()
    }

    pub(super) fn open_palette(&mut self) {
        let mut items = self.menu();
        items.retain(|i| !matches!(i.action, Some(Action::Palette)));
        self.overlay = Some(Overlay::Palette(Palette::new(items)));
    }

    pub(super) fn shortcut(&mut self, ch: char, ctrl: bool) -> Input {
        let ch = match (ctrl, ch.to_ascii_lowercase()) {
            (true, 'r') => '\x12',
            (true, 'k') => {
                self.open_palette();
                return Input::Redraw;
            }
            (true, _) => return Input::Stay,
            (false, '?') => {
                let mut body = String::from(
                    "Navigasi\n↑↓        Pilih atau gulir\nEnter     Buka pilihan\nTab       Beralih antara detail dan daftar\nPgUp/Dn   Gulir sehalaman    Home/End  Awal / akhir\nEsc       Kembali atau keluar dari Beranda\nCtrl+C    Keluar             Ctrl+K    Semua alat\n\nTombol di halaman ini\n",
                );
                for item in self.menu().iter().filter(|i| i.key.is_some()) {
                    body.push_str(&format!("{:<10}{}\n", item.shortcut(), item.label));
                }
                body.push_str(&format!(
                    "\nFolder kerja: {}\nAkar proyek: {}",
                    self.cwd.display(),
                    self.root.display()
                ));
                self.overlay = Some(Overlay::Help { body, scroll: 0 });
                return Input::Redraw;
            }
            (false, ch) => ch,
        };
        let item = self
            .commands()
            .find(|i| i.key == Some(ch))
            .cloned()
            .or_else(|| self.contextual().find(|i| i.key == Some(ch)));
        if let Some(item) = item {
            self.select_item(item)
        } else {
            Input::Stay
        }
    }

    pub(super) fn select_item(&mut self, item: Item) -> Input {
        if let Some(action) = item.action {
            self.invoke(action, item.label)
        } else {
            self.message = item.detail;
            Input::Redraw
        }
    }

    pub(super) fn invoke(&mut self, action: Action, title: String) -> Input {
        if let Action::Run(cmd) = &action
            && cmd.mutation
            && cmd.external != External::Editor
        {
            let mut body = format!("Proyek: {}\n\n", self.root.display());
            if matches!(cmd.args.as_slice(), [command, subcommand, ..] if command == "sprint" && subcommand == "new")
                && self.current().form.is_some()
            {
                body.push_str("Simpan sebagai rencana. Sprint belum dimulai.\n");
                if let [_, _, flag, previous, ..] = cmd.args.as_slice()
                    && flag == "--after"
                {
                    body.push_str(&format!("Lanjutan dari: {previous}\n"));
                }
            }
            if let [command, subcommand, sprint, flag, task] = cmd.args.as_slice()
                && command == "sprint"
                && subcommand == "delete-task"
                && flag == "--task"
            {
                body.push_str(&format!(
                    "Hapus tugas {task} dari sprint {sprint} beserta berkas rinciannya. Tindakan ini tidak bisa dibatalkan.\n\n"
                ));
            }
            if matches!(cmd.args.as_slice(), [command, sub, ..] if command == "refs" && sub == "collect")
            {
                body.push_str(&self.current().body);
                body.push_str("\nGambar lain di proyek tidak berubah.\n\n");
            }
            if let Some(form) = &self.current().form {
                for field in &form.fields {
                    let value = field.value.trim();
                    if !value.is_empty() {
                        let label = if field.choices.is_empty() {
                            value
                        } else {
                            choice_label(field.flag, value)
                        };
                        body.push_str(&format!("{}: {label}\n", field.label));
                    }
                }
                body.push('\n');
            }
            body.push_str(&format!(
                "Perintah: biner {}\n\nTerapkan perubahan ini pada proyek?",
                cmd.args.join(" ")
            ));
            self.overlay = Some(Overlay::confirm(&title, body, action));
            Input::Redraw
        } else if matches!(action, Action::Palette) {
            self.open_palette();
            Input::Redraw
        } else {
            Input::Act(action)
        }
    }

    pub(super) fn overlay_key(&mut self, key: KeyEvent) -> Input {
        if key.code == KeyCode::Esc {
            self.overlay = None;
            return Input::Redraw;
        }
        let jump = usize::from(self.size.1.saturating_sub(12)).clamp(1, 18);
        let overlay = self.overlay.as_mut().unwrap();
        match overlay {
            Overlay::Palette(p) => match key.code {
                KeyCode::Up => p.selected = p.selected.saturating_sub(1),
                KeyCode::Down => {
                    p.selected = (p.selected + 1).min(p.matches.len().saturating_sub(1))
                }
                KeyCode::PageUp => p.selected = p.selected.saturating_sub(jump),
                KeyCode::PageDown => {
                    p.selected = (p.selected + jump).min(p.matches.len().saturating_sub(1))
                }
                KeyCode::Enter => {
                    let Some(item) = p.current().filter(|i| i.action.is_some()).cloned() else {
                        return Input::Stay;
                    };
                    self.overlay = None;
                    return self.select_item(item);
                }
                _ if p.search.key(key) => p.filter(),
                _ => return Input::Stay,
            },
            Overlay::Confirm { apply, action, .. } if key.code == KeyCode::Enter => {
                let input = if *apply {
                    Input::Act(action.clone())
                } else {
                    Input::Redraw
                };
                self.overlay = None;
                return input;
            }
            Overlay::Confirm { apply, .. }
                if matches!(
                    key.code,
                    KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab
                ) =>
            {
                *apply = match key.code {
                    KeyCode::Left => false,
                    KeyCode::Right => true,
                    _ => !*apply,
                };
            }
            Overlay::Help { body, scroll } | Overlay::Confirm { body, scroll, .. } => {
                let limit = render::dialog_limit(body, self.size);
                *scroll = match key.code {
                    KeyCode::Up => scroll.saturating_sub(1),
                    KeyCode::Down => (*scroll + 1).min(limit),
                    KeyCode::PageUp => scroll.saturating_sub(jump),
                    KeyCode::PageDown => (*scroll + jump).min(limit),
                    KeyCode::Home => 0,
                    KeyCode::End => limit,
                    _ => return Input::Stay,
                };
            }
        }
        Input::Redraw
    }
}
