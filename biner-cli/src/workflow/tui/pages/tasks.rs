use super::*;
use std::fmt::Write as _;

const TASK_KINDS: &[&str] = &["", "ui", "logic", "export", "bug-fix"];

fn control(label: impl Into<String>, action: TaskControl) -> Field {
    let mut field = Field::text(label, "", "");
    field.task_control = Some(action);
    field
}

fn new_task_fields() -> [Field; 6] {
    let mut kind = choice("Jenis tugas", "--task-kind", "", TASK_KINDS).optional();
    kind.emit_empty = true;
    [
        field("Judul tugas", "--task", ""),
        kind,
        field("Rincian tugas", "--task-brief", "").optional(),
        field("Kriteria penerimaan", "--task-acceptance", "").optional(),
        control("Tambah kriteria", TaskControl::AddCriterion),
        control("Hapus tugas", TaskControl::RemoveTask),
    ]
}

impl Form {
    pub(super) fn plan_tasks(
        title: &str,
        help: String,
        mut fields: Vec<Field>,
        invocation: Invocation,
    ) -> Action {
        let start = fields.len();
        fields.extend(new_task_fields());
        fields.push(control("+ Tambah tugas", TaskControl::AddTask));
        let mut form = Self::new(title, help, fields, FormTarget::Run(invocation));
        form.number_task_fields(start);
        Action::Form(form)
    }

    fn number_task_fields(&mut self, start: usize) {
        let mut number = self.fields[..start]
            .iter()
            .filter(|field| field.flag == "--task")
            .count();
        for field in &mut self.fields[start..] {
            if field.flag == "--task" {
                number += 1;
            }
            let label = match (field.flag, field.task_control) {
                (_, Some(TaskControl::AddCriterion)) => "+ Tambah kriteria tugas",
                (_, Some(TaskControl::RemoveTask)) => "− Hapus tugas",
                ("--task", _) => "Judul tugas",
                ("--task-kind", _) => "Jenis tugas",
                ("--task-brief", _) => "Rincian tugas",
                ("--task-acceptance", _) => "Kriteria tugas",
                _ => continue,
            };
            field.label = format!("{label} {number:02}");
            if matches!(field.flag, "--task-brief" | "--task-acceptance") {
                field.input_key = Some(format!("{number:02}"));
            }
        }
    }

    pub(in crate::workflow::tui) fn activate_task_control(&mut self) -> Option<Result<()>> {
        let selected = self.selected;
        let focus = match self.fields[selected].task_control? {
            TaskControl::AddTask => {
                self.fields.splice(selected..selected, new_task_fields());
                self.number_task_fields(selected);
                selected
            }
            TaskControl::RemoveTask => {
                if self
                    .fields
                    .iter()
                    .filter(|f| f.flag == "--task")
                    .take(2)
                    .count()
                    < 2
                {
                    return Some(Err("Sprint memerlukan setidaknya satu tugas.".into()));
                }
                let start = self.fields[..selected]
                    .iter()
                    .rposition(|f| f.flag == "--task")
                    .expect("each remove control follows its task title");
                self.fields.drain(start..=selected);
                self.number_task_fields(start);
                start
            }
            TaskControl::AddCriterion => {
                let previous = &self.fields[selected - 1];
                let mut criterion =
                    Field::text(previous.label.clone(), previous.flag, "").optional();
                criterion.input_key.clone_from(&previous.input_key);
                self.fields.insert(selected, criterion);
                selected
            }
        };
        self.select(focus);
        self.edited = true;
        Some(Ok(()))
    }

    pub(in crate::workflow::tui) fn complete_task_args(
        &self,
        invocation: &Invocation,
        args: &mut Vec<String>,
    ) -> Result<()> {
        if !matches!(invocation.args.as_slice(), [command, subcommand, ..] if command == "sprint" && subcommand == "edit-task")
        {
            return Ok(());
        }
        if self
            .fields
            .iter()
            .any(|field| field.flag == "--reset-brief" && field.value == "reset")
        {
            if args.iter().any(|arg| arg.starts_with("--brief=")) {
                return Err("Kosongkan rincian baru sebelum memilih rincian bawaan.".into());
            }
            args.push("--brief=".into());
        }
        if !args.iter().any(|arg| arg.starts_with("--acceptance=")) {
            args.push("--acceptance=".into());
        }
        Ok(())
    }
}

fn task_form(id: &str, task: Option<&Value>) -> Action {
    let (title, label, invocation) = if let Some(task) = task {
        let n = str_at(task, "n");
        (
            format!("Ubah tugas {n}"),
            "Kosongkan rincian baru untuk mempertahankan berkas. Kosongkan kriteria untuk menghapusnya. Perubahan tugas dapat membatalkan bukti pengujian lama.",
            Invocation::write(&["sprint", "edit-task", id, "--task", n]),
        )
    } else {
        (
            "Tambah tugas".into(),
            "Tulis judul dan, bila perlu, rincian serta kriteria penerimaan. Enter meninjau sebelum menyimpan.",
            Invocation::write(&["sprint", "add-task", id]),
        )
    };
    let mut fields = vec![
        field(
            "Judul tugas",
            "--title",
            task.map_or("", |task| str_at(task, "title")),
        ),
        choice(
            "Jenis tugas",
            "--task-kind",
            task.map_or("", |task| str_at(task, "kind")),
            TASK_KINDS,
        )
        .optional(),
        field(
            if task.is_some() {
                "Rincian baru"
            } else {
                "Rincian tugas"
            },
            "--brief",
            "",
        )
        .optional(),
    ];
    if task.is_some() {
        fields.push(choice("Atur ulang rincian", "--reset-brief", "", &["", "reset"]).optional());
    }
    fields.extend(
        task.into_iter()
            .flat_map(|task| entries(task, "acceptance"))
            .filter_map(Value::as_str)
            .map(|text| field("Kriteria penerimaan", "--acceptance", text).optional()),
    );
    if fields.last().is_none_or(|f| f.flag != "--acceptance") {
        fields.push(field("Kriteria penerimaan", "--acceptance", "").optional());
    }
    fields.push(control("+ Tambah kriteria", TaskControl::AddCriterion));
    Form::command(title, label, fields, invocation)
}

fn task_progress(sprint: &Value) -> (usize, usize) {
    entries(sprint, "tasks").fold((0, 0), |(accepted, total), task| {
        (
            accepted + usize::from(task["status"] == "verified"),
            total + 1,
        )
    })
}

impl App {
    pub(super) fn sprint_tasks(&self, id: &str) -> Result<Page> {
        let value = self.query(&["sprint", "show", id])?;
        let sprint = &value["sprint"];
        let mut items = Vec::new();
        if sprint["status"] != "completed" {
            items.push(
                item(
                    "+ Tambah tugas",
                    "Masukkan judul, jenis, rincian, dan kriteria penerimaan untuk tugas baru.",
                    task_form(id, None),
                )
                .key('a'),
            );
        }
        let (accepted, total) = task_progress(sprint);
        for (index, task) in entries(sprint, "tasks").enumerate() {
            let n = str_at(task, "n");
            let mut detail = format!("Urutan: {}/{}\n{}", index + 1, total, task_details(task));
            if let Some(line) = str_at(task, "brief")
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty() && !line.starts_with('#'))
            {
                let mut chars = line.chars();
                let end = chars.by_ref().take(160).map(char::len_utf8).sum::<usize>();
                let more = if chars.next().is_some() { "…" } else { "" };
                let _ = write!(detail, "\n\nRincian tugas: {}{more}", &line[..end]);
            }
            items.push(item(
                format!(
                    "{n} · {} · {}",
                    display_label(str_at(task, "status")),
                    str_at(task, "title")
                ),
                detail,
                go(Route::SprintTask(id.into(), n.into())),
            ));
        }
        let mut page = Page::new(
            format!("Daftar tugas · {id}"),
            format!(
                "{accepted}/{total} tugas diterima. Pilih baris tugas untuk membaca rincian dan melihat tindakan yang tersedia."
            ),
            items,
        );
        page.json = Some(value);
        Ok(page)
    }

    pub(super) fn sprint_task(&self, id: &str, n: &str) -> Result<Page> {
        let mut value = self.query(&["sprint", "show", id])?;
        let sprint = &value["sprint"];
        let (index, task) = entries(sprint, "tasks")
            .enumerate()
            .find(|(_, task)| task["n"].as_str() == Some(n))
            .ok_or_else(|| format!("Tugas {n} tidak ditemukan di sprint {id}."))?;
        let (accepted, total) = task_progress(sprint);
        let mut items = Vec::new();
        let mutable = sprint["status"] != "completed" && task["status"] != "verified";
        if mutable {
            items.push(item(
                "Ubah tugas",
                "Ubah judul, jenis, rincian, atau kriteria penerimaan. Perubahan dapat membatalkan bukti pengujian lama.",
                task_form(id, Some(task)),
            ).key('e'));
            if total - accepted > 1 {
                items.push(item(
                    "Pindahkan tugas",
                    "Tentukan posisi baru tanpa mengubah nomor tugas. Urutan prasyarat dan tugas yang sudah diterima tetap terlindungi.",
                    Form::command(
                        "Pindahkan tugas",
                        format!("Posisi saat ini: {}. Pilih posisi {}–{total}. Memindahkan tugas yang sedang dikerjakan dapat membatalkan bukti lamanya.", index + 1, accepted + 1),
                        vec![field("Posisi baru", "--to", (index + 1).to_string())],
                        Invocation::write(&["sprint", "move-task", id, "--task", n]),
                    ),
                ).key('m'));
            }
        }
        if let Some(path) = task["file"].as_str() {
            let path = if path.starts_with("docs/") {
                PathBuf::from(path)
            } else {
                PathBuf::from("docs/sprints").join(id).join(path)
            };
            items.push(item(
                "Baca berkas rincian",
                "Buka rincian Markdown lengkap tanpa mengubah tugas.",
                Action::File(path),
            ));
        }
        if mutable && total > 1 {
            items.push(item(
                "Hapus tugas",
                "Hapus tugas dan berkas rinciannya dari sprint. Ketik nomor tugas, lalu konfirmasi. Biner menolak penghapusan prasyarat tugas lain.",
                Action::Form(Form::new(
                    "Hapus tugas",
                    format!("Ketik {n} untuk menghapus “{}” dari sprint {id}, lalu tinjau konfirmasi.", str_at(task, "title")),
                    vec![field("Nomor tugas", "", "")],
                    FormTarget::ConfirmExact {
                        id: n.into(),
                        invocation: Invocation::write(&["sprint", "delete-task", id, "--task", n]),
                    },
                )),
            ));
        }
        let guidance = if sprint["status"] == "completed" {
            "\nSprint sudah selesai. Tugas hanya dapat dibaca."
        } else if task["status"] == "verified" {
            "\nTugas sudah diterima dan tidak dapat diubah."
        } else {
            ""
        };
        let mut body = format!(
            "Sprint {id} · Posisi {}/{total}{guidance}\n\n{}",
            index + 1,
            task_details(task)
        );
        let brief = str_at(task, "brief").trim();
        if !brief.is_empty() {
            let _ = write!(body, "\n\nRincian tugas:\n{brief}");
        }
        let mut page = Page::new(
            format!("Tugas {n} · {}", str_at(task, "title")),
            body,
            items,
        );
        page.json = Some(std::mem::take(&mut value["sprint"]["tasks"][index]));
        Ok(page)
    }
}
