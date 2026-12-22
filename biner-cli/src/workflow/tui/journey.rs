use super::{Action, App, Item, Page, Route, choice_label};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Stage {
    Discover,
    Decide,
    Setup,
    Plan,
    References,
    Design,
    Prototype,
    Audit,
    Build,
    Qa,
    Review,
    Release,
    Close,
    Iterate,
}

use Stage::*;

// Each endpoint is inclusive. The rail and map describe the same progression.
pub(super) const GROUPS: &[(&str, Stage)] = &[
    ("Ide", Decide),
    ("Persiapan", Setup),
    ("Rencana", Plan),
    ("Desain", Audit),
    ("Pengerjaan", Build),
    ("Pengujian", Qa),
    ("Peninjauan", Close),
    ("Iterasi", Iterate),
];

pub(super) fn group(stage: Stage) -> &'static str {
    GROUPS
        .iter()
        .find(|(_, end)| stage <= *end)
        .expect("every stage belongs to a group")
        .0
}

const STEPS: &[(Stage, &str, &str)] = &[
    (
        Discover,
        "Cari masalah",
        "Cari masalah yang sering terjadi. Mulai dari orang yang bisa kamu hubungi dan uji dugaan dengan prompt riset.",
    ),
    (
        Decide,
        "Putuskan ide",
        "Tinjau bukti, lalu catat keputusan pemilik: hentikan, uji lagi, atau lanjut ke persiapan. Prompt bukan persetujuan.",
    ),
    (
        Setup,
        "Siapkan proyek",
        "Pilih Web, iOS, atau Campuran. Tinjau inisialisasi atau adopsi dokumen sebelum menulis berkas.",
    ),
    (
        Plan,
        "Rencanakan sprint",
        "Satu sprint berisi beberapa tugas untuk satu tujuan. Periksa rencana, lalu mulai sprint secara terpisah.",
    ),
    (
        References,
        "Pilih arah desain",
        "Gunakan gambar dari galeri, mulai dari nol berdasarkan brief, atau lanjutkan desain Figma yang sudah ada.",
    ),
    (
        Design,
        "Tentukan desain",
        "Tinjau arah desain dan contohnya. Catat keputusan sebelum membuat prototipe.",
    ),
    (
        Prototype,
        "Coba prototipe",
        "Coba interaksi utama. Catat bagian yang sudah berfungsi dan yang perlu diperbaiki.",
    ),
    (
        Audit,
        "Periksa desain",
        "Bandingkan hasil dengan cakupan yang disetujui. Pastikan serah terima desain terbaru sudah ditinjau sebelum pengerjaan.",
    ),
    (
        Build,
        "Kerjakan tugas",
        "Mulai satu tugas, kerjakan, lalu catat pengujian dan buktinya. Terima tugas secara terpisah. Ulangi untuk setiap tugas.",
    ),
    (
        Qa,
        "Uji sprint",
        "Jalankan uji regresi. Catat perintah, kode keluar, berkas bukti, dan hasilnya. Hanya hasil lulus yang bisa ditinjau.",
    ),
    (
        Review,
        "Tinjau hasil",
        "Periksa hasil dan bukti visual jika ada. Ulangi pengujian bila perlu, tutup secara lokal, atau rencanakan rilis.",
    ),
    (
        Release,
        "Rencanakan rilis",
        "Periksa rencana rilis. Publikasi perlu persetujuan terpisah. Peta ini tidak mengunggah atau menerbitkan apa pun.",
    ),
    (
        Close,
        "Tutup sprint",
        "Setelah pengujian lulus, catat hasil dari tahap peninjauan atau rilis. Sprint selesai bukan bukti publikasi.",
    ),
    (
        Iterate,
        "Rencanakan lanjutan",
        "Baca hasil sprint yang selesai, lalu rencanakan perbaikan. Sprint lanjutan memerlukan tugas dan pengujian baru.",
    ),
];

impl App {
    pub(super) fn stage(&self) -> Stage {
        let state = &self.state;
        match state["project_state"].as_str() {
            Some("invalid") => Setup,
            _ if self.needs_sprint_choice() => Plan,
            Some("empty" | "legacy") => match state["decision"].as_str() {
                Some("STOP" | "TEST") => Decide,
                Some("BUILD") => Setup,
                _ if self.existing_documents() || state["task_kind"] == "setup" => Setup,
                _ => Discover,
            },
            Some("completed") => Iterate,
            Some("planned" | "configured") => Plan,
            _ => match state["phase"].as_str() {
                Some("references") => References,
                Some("design") => Design,
                Some("prototype") => Prototype,
                Some("audit") => Audit,
                Some("development") => Build,
                Some("qa") => Qa,
                Some("review") => Review,
                Some("release") => Release,
                _ => Plan,
            },
        }
    }

    pub(super) fn learn(&self) -> Page {
        let lead = &self.pages[0].items[0];
        let action = lead
            .action
            .clone()
            .expect("Home always has a starting action");
        let tip = match &action {
            Action::Form(_) => {
                "Pilih bidang dengan Spasi atau langsung tekan Enter untuk melewati. Belum ada file yang dibuat."
            }
            Action::Open(route) => match route {
                Route::Research => "Periksa hasil riset sebelum memilih STOP, TEST, atau BUILD.",
                Route::Task => {
                    "Baca brief dan hasil terakhir sebelum memilih tindakan untuk tugas ini."
                }
                Route::Setup => {
                    "Cek folder dan platform. Tinjau file yang akan dibuat atau diimpor sebelum mengonfirmasi."
                }
                Route::Sprints if self.state["project_state"] == "configured" => {
                    "Tekan A. Contoh tujuan: cegah pesanan ganda. Menyimpan rencana tidak memulai sprint."
                }
                Route::Sprints if self.state["project_state"] == "completed" => {
                    "Buka sprint yang selesai, baca hasilnya, lalu tekan N untuk merencanakan perbaikan."
                }
                Route::Sprints => {
                    "Bandingkan ID dan status sprint, lalu buka salah satunya. Membuka sprint tidak memulai atau melanjutkan pekerjaan."
                }
                Route::Sprint(_) => {
                    "Tekan Tab untuk memeriksa tujuan dan bukti yang kurang, misalnya berkas hasil pengujian."
                }
                Route::Files => {
                    "Periksa folder dan berkas seperti biner.toml. Setelah memperbaiki masalah, tekan Ctrl+R untuk memuat ulang."
                }
                Route::Prompts => {
                    "Pilih prompt validasi untuk menguji ide, misalnya lewat wawancara dengan pemilik toko. Keputusan membangun tetap terpisah."
                }
                _ => "Tekan Tab untuk membaca detail sebelum memilih tindakan.",
            },
            _ => "Tekan Tab untuk melihat detail.",
        };
        let mut topics = vec![
            Item::new(
                "Apa langkah saya sekarang?",
                format!(
                    "Enter: {}\n{}\n\n{tip}\n\nRekomendasi mengikuti kondisi proyek di folder ini. Gunakan ↑↓ untuk memilih pertanyaan lain.",
                    lead.label, lead.detail
                ),
                action,
            ),
            Item::new(
                "Bagaimana cara menguji ide?",
                "Enter: Cari atau uji ide\n\nPilih sesuai titik awal kamu. Contoh masalah: pesanan yang sama diimpor dua kali. Tekan Enter, lalu tulis siapa yang bisa kamu hubungi.\n\nTekan Enter untuk membuat prompt, lalu C untuk menyalinnya. Tempel di OMP dan kembali setelah riset selesai. Biner tidak menjalankan OMP.",
                Action::Open(Route::Discovery),
            ),
        ];
        if matches!(
            self.state["project_state"].as_str(),
            Some("empty" | "legacy")
        ) && !matches!(self.state["decision"].as_str(), Some("STOP" | "TEST"))
        {
            topics.push(Item::new("Bagaimana cara menyiapkan folder ini?", "Enter: Siapkan proyek\n\nPilih proyek baru atau tinjau dokumen yang ada. Untuk proyek baru, tekan Spasi untuk memilih platform, Tab untuk mengisi nama, lalu Enter untuk melihat file yang akan dibuat. Periksa tujuan dan konflik sebelum menerapkan.", Action::Open(Route::Setup)));
        }
        topics.extend([
            Item::new("Bagaimana cara merencanakan sprint?", "Enter: Semua sprint\n\nSatu sprint berisi beberapa tugas untuk satu tujuan. Selesaikan hambatan dahulu. Setelah proyek siap, tekan I lalu A untuk membuat rencana.\n\nContoh tujuan: cegah pesanan ganda. Tekan Tab. Tugas pertama: tolak ID pesanan yang sudah ada. Enter untuk meninjau, Esc untuk membatalkan. Menyimpan rencana tidak memulai sprint.", Action::Open(Route::Sprints)),
            Item::new("Apa yang saya berikan kepada OMP?", "Enter: Konteks OMP\n\nPeriksa urutan baca dan izin pengerjaan. Misalnya, untuk tugas menolak ID ganda, tinjau instruksi untuk OMP setelah tugas diizinkan.\n\nC di halaman konteks menyalin urutan baca. C pada hasil prompt menyalin instruksinya. Tempelkan sendiri ke OMP. Menyalin tidak menjalankan OMP.", Action::Open(Route::Omp)),
            Item::new("Bagaimana cara menyelesaikan pekerjaan?", "Enter: Peta alur\n\nPilih Kerjakan tugas. Mulai tugas sebelum bekerja. Jalankan pengujian di luar Biner, misalnya impor pesanan dua kali dan pastikan hanya satu yang tersimpan.\n\nCatat perintah, kode keluar, berkas bukti, dan hasilnya. Terima tugas yang lulus secara terpisah. Setelah semua tugas diterima, uji seluruh sprint dan tinjau hasilnya. Menutup sprint tidak menerbitkan produk.", Action::Open(Route::Map)),
        ]);
        Page::new("Panduan · Pilih pertanyaan", "", topics)
    }

    pub(super) fn map(&self) -> Page {
        let state = &self.state;
        let current = self.stage();
        let id = state["sprint_id"].as_str();
        let visual = state["surfaces"].as_array().is_some_and(|s| !s.is_empty());
        let mut items = Vec::with_capacity(STEPS.len());
        let mut selected = 0;
        for &(stage, title, description) in STEPS {
            let visual_step = (References..=Audit).contains(&stage);
            let badge = if stage == current {
                selected = items.len();
                match state["project_state"].as_str() {
                    Some("invalid") => "Perbaiki",
                    _ if self.needs_sprint_choice() => "Pilih",
                    Some("blocked") => "Terhambat",
                    _ if state["blocked"] == true => "Terhambat",
                    Some("paused") => "Dijeda",
                    Some("planned") => "Rencana",
                    Some("completed") => "Berikutnya",
                    Some("active") => "Kini",
                    _ => "Mulai",
                }
            } else if visual_step && !visual {
                if id.is_some() && state["surfaces"].is_array() {
                    "Dilewati"
                } else {
                    "Jika visual"
                }
            } else if stage == Release && current != Close {
                "Opsional"
            } else if id.is_some() && stage >= Plan && stage < current {
                "Dilalui"
            } else {
                ""
            };
            let (route, destination) = match stage {
                Discover => (Route::Discovery, "Cari atau uji ide"),
                Decide => (Route::Research, "Tinjau hasil riset"),
                Setup if state["project_state"] == "invalid" => (Route::Files, "Berkas proyek"),
                Setup => (Route::Setup, "Siapkan proyek"),
                Plan | Iterate => (Route::Sprints, "Semua sprint"),
                References if visual && id.is_some() => {
                    (Route::Sprint(id.unwrap().into()), "Pilihan desain sprint")
                }
                References => (Route::Gallery(Vec::new()), "Galeri referensi"),
                Design | Prototype | Audit if visual => (Route::Design, "Serah terima desain"),
                Design | Prototype | Audit => (Route::Standards, "Standar visual"),
                _ => match id {
                    Some(id) => (Route::Sprint(id.into()), "Tindakan sprint"),
                    None => (Route::Sprints, "Semua sprint"),
                },
            };
            let mut item = Item::new(
                title,
                format!(
                    "Tahap: {}\n{description}\n\nEnter: {destination}",
                    group(stage)
                ),
                Action::Open(route),
            );
            item.badge = Some(badge);
            items.push(item);
        }
        let lead = &self.pages[0].items[0];
        let mut body = format!("Saat ini: {}\n{}", lead.label, lead.detail);
        if let Some(decision) = state["decision"].as_str() {
            body.push_str(&format!(
                "\nKeputusan pemilik: {}",
                choice_label("--decision", decision)
            ));
        }
        body.push_str("\n\nAlur ini mengikuti sprint, bukan nomor langkah di indiehacker.md.\nTahap desain hanya untuk sprint visual. Membuka tahap tidak memajukan sprint.");
        let mut page = Page::new("Peta alur", body, items);
        page.selected = selected;
        page
    }
}
