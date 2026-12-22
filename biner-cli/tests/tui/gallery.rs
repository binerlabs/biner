use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};

fn image_payload(screen: &Screen) -> Vec<u8> {
    let mut encoded = String::new();
    let mut last = false;
    for command in screen.raw.split("\x1b_G").skip(1) {
        let command = command.split_once("\x1b\\").unwrap().0;
        let Some((header, data)) = command.split_once(';') else {
            continue;
        };
        assert!(!last && data.len() <= 4096 && data.len().is_multiple_of(4));
        if encoded.is_empty() {
            assert!(header.contains("a=T,f=100") && header.contains("C=1"));
        }
        last = header.ends_with("m=0");
        assert!(last || header.ends_with("m=1"));
        encoded.push_str(data);
    }
    assert!(last);
    STANDARD.decode(encoded).unwrap()
}

#[test]
fn native_gallery_zooms_repositions_and_clears_without_importing() {
    let tmp = tempfile::tempdir().unwrap();
    let mut tui = Session::start_with_env(
        tmp.path(),
        true,
        None,
        &[
            ("TERM", "xterm-ghostty"),
            ("COLORTERM", "truecolor"),
            ("LC_ALL", "en_US.UTF-8"),
            ("BINER_GALLERY_URL", ""),
        ],
    );
    tui.show(&["BINER"]);
    tui.key(b"g");
    let view = tui.show(&["Bloom Icon", "P Perbesar", "1024 × 1024 px"]);
    assert!(!view.raw.contains('▀'));
    assert_eq!(
        image_payload(&view),
        include_bytes!("../../assets/gallery/app-icon-1.png").as_slice()
    );
    tui.key(b"p");
    let zoom = tui.show(&["P Perkecil", "Bloom Icon"]);
    assert!(!zoom.contains("Lunar Icon"));
    assert!(zoom.raw.contains("\x1b_Ga=p,") && zoom.raw.contains("c=42,r=21"));
    assert!(!zoom.raw.contains("a=T,"));
    tui.resize(100, 36);
    tui.frame("larger image after resizing", |v| {
        v.raw.contains("c=66,r=33")
    });
    tui.key(b"\x1b[B");
    let next = tui.show(&["Lunar Icon", "P Perkecil", "app-icon-2@1"]);
    assert_eq!(
        image_payload(&next),
        include_bytes!("../../assets/gallery/app-icon-2.png").as_slice()
    );
    tui.key(ESC);
    tui.show(&["P Perbesar", "app-icon-2@1", "Bloom Icon"]);
    tui.key(ESC);
    let home = tui.show(&["Mau mulai"]);
    assert!(home.raw.contains("\x1b_Ga=d,d=I,"));
    assert!(!tmp.path().join("docs/design").exists());
    tui.restores_and_exits(CTRL_C);
}

#[test]
fn multiplexer_falls_back_to_colored_cells_even_in_fullscreen() {
    let tmp = tempfile::tempdir().unwrap();
    let mut tui = Session::start_with_env(
        tmp.path(),
        true,
        None,
        &[
            ("TERM", "xterm-ghostty"),
            ("TMUX", "test"),
            ("COLORTERM", "truecolor"),
            ("LC_ALL", "en_US.UTF-8"),
            ("BINER_GALLERY_URL", ""),
        ],
    );
    tui.show(&["BINER"]);
    tui.key(b"g");
    let normal = tui.show(&["P Perbesar", "▀"]);
    assert!(!normal.raw.contains("\x1b_G"));
    tui.key(b"P");
    let full = tui.show(&["P Perkecil", "▀"]);
    assert!(!full.raw.contains("\x1b_G"));
    assert!(full.raw.matches('▀').count() > normal.raw.matches('▀').count());
    tui.key(b"p");
    tui.show(&["P Perbesar", "▀"]);
    tui.restores_and_exits(CTRL_C);
}

#[test]
fn gallery_renders_filters_and_saves_only_after_confirmation() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    run_json(
        root,
        &[
            "init",
            "--platform",
            "web",
            "--name",
            "Gallery",
            "--execute",
        ],
    );
    run_json(
        root,
        &[
            "sprint",
            "new",
            "visual",
            "--goal",
            "Set direction",
            "--task",
            "Draw icon",
            "--surface",
            "app-icon",
        ],
    );
    run_json(root, &["sprint", "start", "visual"]);
    let mut tui = Session::start_with_env(
        root,
        true,
        None,
        &[
            ("TERM", "xterm-256color"),
            ("COLORTERM", "truecolor"),
            ("LC_ALL", "en_US.UTF-8"),
            ("BINER_GALLERY_URL", ""),
        ],
    );
    tui.show(&["Pilih arah desain"]);
    tui.key(ENTER);
    let screen = tui.page("Sprint visual", "Gunakan referensi");
    assert!(screen.contains("Desain dari nol") && screen.contains("Gunakan desain yang sudah ada"));
    assert!(!screen.contains("Lanjut ke desain"));
    tui.click(&screen, "Ubah bagian visual");
    tui.show(&["[ ] Antarmuka aplikasi", "[x] Ikon aplikasi"]);
    tui.key(b" ");
    tui.show(&["[x] Antarmuka aplikasi", "[x] Ikon aplikasi"]);
    tui.key(b"s");
    tui.confirm("Simpan bagian visual");
    tui.key(CONFIRM);
    tui.show(&["Buka sprint"]);
    tui.key(ENTER);
    tui.page("Sprint visual", "Gunakan referensi");
    tui.key(ENTER);
    let view = tui.show(&["Galeri bawaan", "Bloom Icon", "▀"]);
    assert!(view.raw.contains("38;2;"));
    tui.key(ENTER);
    let usage = tui.page("Gunakan gambar untuk apa?", "Ikon aplikasi");
    tui.click(&usage, "Ikon aplikasi");
    tui.show(&["1 dipilih", "✓ Bloom Icon"]);
    tui.key(b"/");
    tui.page("Cari gambar", "Pencarian");
    tui.key(b"evening\r");
    let filtered = tui.show(&["Evening Tide", "1 gambar", "1 dipilih"]);
    assert!(!filtered.contains("Bloom Icon"));
    tui.key(ENTER);
    tui.page("Gunakan gambar untuk apa?", "Antarmuka aplikasi");
    tui.key(ENTER);
    tui.show(&["2 dipilih", "S Simpan"]);
    tui.key(b"s");
    tui.page("Tinjau pilihan gambar", "Simpan referensi");
    tui.key(ENTER);
    tui.confirm("Simpan referensi");
    let pins = root.join("docs/design/REFERENCES.json");
    assert!(!pins.exists());
    tui.key(CONFIRM);
    tui.page("Referensi tersimpan", "Lanjut ke desain");
    let pins: Value = serde_json::from_slice(&fs::read(pins).unwrap()).unwrap();
    for (surface, id) in [("app-icon", "app-icon-1"), ("app-ui", "app-ui-2")] {
        let pin = pins["pins"]
            .as_array()
            .unwrap()
            .iter()
            .find(|pin| pin["surface"] == surface)
            .unwrap();
        assert_eq!(pin["id"], id);
        assert!(root.join(pin["path"].as_str().unwrap()).is_file());
    }
    tui.key(ENTER);
    tui.confirm("Lanjut ke desain");
    tui.key(CONFIRM);
    tui.show(&["Buka sprint"]);
    tui.key(ENTER);
    let design = tui.page("Sprint visual", "Tinjau desain");
    assert!(!design.contains("Catat hasil desain"));
    tui.key(ENTER);
    tui.page("Serah terima desain", "Siapkan instruksi Figma");
    tui.restores_and_exits(CTRL_C);
}
