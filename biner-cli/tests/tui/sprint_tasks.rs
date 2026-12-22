use super::*;

fn init(root: &Path) {
    run_json(
        root,
        &["init", "--platform", "web", "--name", "Tasks", "--execute"],
    );
}

fn tasks(root: &Path, sprint: &str) -> Vec<Value> {
    run_json(root, &["sprint", "show", sprint])["sprint"]["tasks"]
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn plan_accepts_more_than_three_tasks_and_removing_a_group_keeps_other_details() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    init(root);
    let mut tui = Session::start(root, true, None);
    tui.show(&["Beranda"]);
    tui.key(b"i");
    tui.page("Semua sprint", "Rencanakan sprint baru");
    tui.key(ENTER);
    tui.page("Rencanakan sprint baru", "Judul tugas 01");
    tui.key(b"Import\t\t\t\t\tRead a list\t\x1b[C\tLoad the rows\tRows are visible\t\rOrdering is retained\t\t\t\r");
    tui.page("Rencanakan sprint baru", "› Judul tugas 02");
    for (input, next) in [
        (b"Parse the list\t\t\t\t\t\t\r".as_slice(), "03"),
        (b"Map the rows\t\t\t\t\t\t\r", "04"),
        (b"Discard this task\t\t\t\t\t\t\r", "05"),
    ] {
        tui.key(input);
        tui.page("Rencanakan sprint baru", &format!("› Judul tugas {next}"));
    }
    tui.key(b"Persist the rows\t\tCommit in a transaction\tWrites survive a restart\t\t\t");
    for _ in 0..7 {
        tui.key(b"\x1b[Z");
    }
    tui.page("Rencanakan sprint baru", "› − Hapus tugas 04");
    tui.key(ENTER);
    tui.page("Rencanakan sprint baru", "› Judul tugas 04");
    tui.key(ENTER);
    tui.confirm("Rencanakan sprint baru");
    assert!(!root.join("docs/sprints/sprint-001").exists());
    tui.key(CONFIRM);
    tui.page("Sprint direncanakan · sprint-001", "Buka sprint");
    let tasks = tasks(root, "sprint-001");
    assert_eq!(
        tasks
            .iter()
            .map(|t| t["title"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "Read a list",
            "Parse the list",
            "Map the rows",
            "Persist the rows"
        ]
    );
    assert_eq!(tasks[0]["kind"], "ui");
    assert_eq!(tasks[1]["kind"], "logic");
    assert!(
        tasks[0]["brief"]
            .as_str()
            .unwrap()
            .contains("Load the rows")
    );
    assert_eq!(
        tasks[0]["acceptance"],
        serde_json::json!(["Rows are visible", "Ordering is retained"])
    );
    assert!(
        tasks[3]["brief"]
            .as_str()
            .unwrap()
            .contains("Commit in a transaction")
    );
    assert_eq!(
        tasks[3]["acceptance"],
        serde_json::json!(["Writes survive a restart"])
    );
    tui.restores_and_exits(CTRL_C);
}

#[test]
fn task_management_targets_stable_numbers_and_requires_explicit_delete() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    init(root);
    run_json(
        root,
        &[
            "sprint", "new", "manage", "--goal", "Ship", "--task", "Existing",
        ],
    );
    let mut tui = Session::start(root, true, None);
    tui.show(&["Beranda"]);
    tui.resize(110, 30);
    tui.key(b"i");
    tui.page("Semua sprint", "manage");
    tui.key(ENTER);
    tui.page("Sprint manage", "Kelola tugas sprint");
    tui.key(b"t");
    tui.page("Daftar tugas · manage", "+ Tambah tugas");
    tui.key(b"a");
    tui.page("Tambah tugas", "Judul tugas");
    tui.key(b"Added\t\x1b[C\tNew brief\tCheck success\r");
    tui.confirm("Tambah tugas");
    tui.key(CONFIRM);
    tui.page("Tugas ditambahkan · manage", "Buka daftar tugas");
    tui.key(ENTER);
    let page = tui.page("Daftar tugas · manage", "02 · Belum dimulai · Added");
    tui.click(&page, "02 · Belum dimulai · Added");
    tui.show(&[
        "Tugas 02 · Added",
        "Ubah tugas",
        "Jenis tugas: Antarmuka",
        "Check success",
        "New brief",
    ]);
    tui.key(b"e");
    tui.page("Ubah tugas 02", "Judul tugas");
    tui.key(b" again\r");
    tui.confirm("Ubah tugas 02");
    tui.key(CONFIRM);
    tui.page("Tugas diubah · manage", "Buka daftar tugas");
    assert_eq!(
        tasks(root, "manage")[1]["acceptance"],
        serde_json::json!(["Check success"])
    );
    tui.key(ESC);
    tui.page("Tugas 02 · Added again", "Pindahkan tugas");
    tui.key(b"m");
    tui.page("Pindahkan tugas", "Posisi baru");
    tui.key(b"\x7f1\r");
    tui.confirm("Pindahkan tugas");
    tui.key(CONFIRM);
    tui.page("Tugas dipindahkan · manage", "Buka daftar tugas");
    let reordered = tasks(root, "manage");
    assert_eq!(reordered[0]["n"], "02");
    assert_eq!(reordered[0]["title"], "Added again");
    assert_eq!(reordered[1]["n"], "01");
    tui.key(ESC);
    let page = tui.page("Tugas 02 · Added again", "Hapus tugas");
    tui.click(&page, "Hapus tugas");
    tui.page("Hapus tugas", "Nomor tugas");
    tui.key(b"01\r");
    tui.show(&["ID tidak cocok. Tidak ada perubahan."]);
    assert_eq!(tasks(root, "manage").len(), 2);
    tui.key(b"\x7f2\r");
    tui.confirm("Hapus tugas");
    tui.key(ENTER);
    tui.page("Hapus tugas", "Nomor tugas");
    assert_eq!(tasks(root, "manage").len(), 2);
    tui.key(ENTER);
    tui.confirm("Hapus tugas");
    tui.key(CONFIRM);
    tui.page("Tugas dihapus · manage", "Buka daftar tugas");
    let remaining = tasks(root, "manage");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["n"], "01");
    tui.restores_and_exits(CTRL_C);
}
