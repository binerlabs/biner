# Checklist pemilik · Biner Universal Workflow v1.1

## Mulai dari sini

Cukup ceritakan tujuanmu ke OMP. Tidak perlu memilih folder template atau menghafal nomor step.

- **Belum punya ide:** “Cari masalah yang layak dibuat jadi produk Web.” Untuk iOS, OMP mulai dari riset 01. Pilih produk setelah melihat kandidatnya.
- **Sudah punya ide:** “Bikin pelacak langganan untuk iOS. Tunjukkan tagihan minggu ini di layar utama.” OMP bisa mulai di Figma tanpa PDF. Untuk Web, sepakati hasil pertama yang bisa diuji.
- **Sudah ada proyek:** “Lanjutin proyek ini.” OMP memeriksa progres dan tugas yang belum selesai. Pilih ID hanya kalau ada beberapa sprint yang mungkin dilanjutkan. Tinjau konflik sebelum menyetujui adopsi atau migrasi. Proyek lama tidak berubah otomatis.
- **iOS dan Web:** pilih Mixed jika Web adalah produk atau target tersendiri. Satu sprint hanya untuk satu target. Situs promosi dan bantuan bawaan aplikasi iOS tetap ikut iOS, bukan sprint Web terpisah.

## Saat sprint berjalan

- Tinjau tujuan, batas pekerjaan dan hasil yang harus bisa dibuktikan. OMP menangani satu tugas per sesi. Untuk melanjutkan, cukup minta OMP meneruskan pekerjaan; tidak perlu menyalin perintah terminal.
- Kalau ada perubahan visual, pilih referensi yang benar-benar ditampilkan, arah baru dari brief, atau file Figma yang sudah ada. Tinjau contoh layar dan kondisi sulit, lalu desain lengkap dan interaksinya. Pilihan arah belum berarti desain disetujui. Perbaikan nonvisual tidak perlu desain baru.
- Untuk desain baru atau desain ulang di Web dan iOS, OMP memakai Mobbin MCP jika terhubung dan relevan. Kalau riset terhambat, cukup bantu pulihkan akses atau setujui cara riset lain saat diminta. Desain yang sudah disetujui tidak perlu diriset ulang.
- Berikan hanya akses atau keputusan yang memang kurang. Login dan MFA dilakukan sendiri. Jangan kirim kata sandi, kode MFA, token, atau kunci lewat chat.
- Setelah QA dan peninjauan, sprint boleh ditutup tanpa publikasi. Persetujuan desain, pengeluaran, pengajuan dan rilis tetap terpisah.

## Web mandiri

Jika diminta, konfirmasi target, akun, lingkungan dan domain. Untuk deploy, periksa pratinjau perubahan Cloudflare Workers dan setujui hanya digest yang sesuai. Pratinjau bukan bukti produksi sudah aktif. Untuk Web saja, berhenti di sini; tidak perlu akun Apple atau simulator.

## Khusus iOS dan situs bawaannya

Nomor di bawah merujuk ke checkpoint iOS, bukan nomor sprint. Step yang tidak tercantum tidak punya tindakan manual. Step 01–04 dan PDF hanya untuk jalur riset. Kalau langsung dari ide, mulai di 05.

## CLI dan alat pendukung

Siapkan sesuai step, bukan semuanya di awal.

- **Workflow:** OMP (`omp`), Biner (`biner`, mulai Step 07 untuk iOS).
- **Riset:** App Store Connect (`asc`) untuk cek portofolio, Ardia (`ardia`) untuk web interaktif lain. Pencarian publik lewat OMP.
- **PDF · Step 04:** HTML/CSS → Chrome → cek dengan Poppler. OMP menyimpan HTML, CSS, dan gambar di `PRODUCT_VISUAL_DESIGN_BRIEF.source/` untuk revisi.
- **Proyek iOS:** `git`, GitHub (`gh`), `swift`, `xcodegen`, `xcodebuild`, `xcrun simctl`, `swiftlint`. CloudKit: `xcrun cktool`.
- **Layanan app:** RevenueCat (`rc`), Sentry (`sentry`), PostHog (`posthog-cli`).
- **Website:** Node.js (`node`, `npm`), Cloudflare (`cf`). OMP menguji situs lewat Ardia CLI di tab latar baru, atau browser terisolasi jika diperlukan. Tab kerja tidak perlu ditutup.
- **MCP, bukan CLI:** OpenASO, Figma, Mobbin.

## Step 01

- **Sebelum — Required:** folder riset yang disetujui dengan aturan dan playbook proyek beserta `platforms/ios.md` dan `manual.md`.
- <a id="openaso-mcp"></a>**Sebelum — OpenASO:** buka app → Settings → MCP Server → Enable MCP server. Biarkan terbuka. Jika tidak tersedia, riset tetap lanjut.
- **Jika diminta:** login dan MFA di Ardia untuk sumber riset, atau pilih “lewati”.
- **Jika hasil masih parsial:** lanjutkan Step 01 dari catatan riset. Tunggu sampai ada tiga kandidat yang masing-masing punya bukti penggunaan atau penjualan terbaru dari kompetitor langsung. Data pendapatan tidak wajib.
- **Sesudah Step 01 lengkap:** gunakan deskripsi fungsi dari Step 01 (misalnya “Workout Log Tracker”) untuk meminta preview satu kandidat per giliran di Step 02. Satu preview bisa terdiri dari beberapa gambar tanpa perlu diminta satu per satu. Setelah melihat ketiganya, pilih satu aplikasi. Nama aplikasi baru diusulkan dan disetujui di Step 03.

## Step 03

Untuk jalur langsung dari ide, tinjau dua hal berikut di Step 05.

- **Alur pertama kali buka:** saat meninjau konsep, cek urutan 13 tahap di S23. Untuk tahap 7, cek minimal tiga kartu lengkap. Kalau ulasan asli belum cukup, gunakan kartu fiktif dengan foto profil sintetis, nama fiktif, bintang, dan kutipan karangan. Untuk ulasan asli yang dipakai, cek sumber dan izin penggunaannya. Panduan dan referensi produk tidak menggantikan ulasan.
- **Saat menyetujui produk baru:** periksa manfaat berkelanjutan dan biaya layanan untuk tiap aplikasi. Harga AS: Weekly US$3,99 per minggu dan Yearly US$34,99 per tahun diperpanjang otomatis. Lifetime US$39,99 sekali bayar untuk satu aplikasi jadi pilihan utama. Setujui perubahan secara eksplisit jika penawaran ini tidak cocok.

<a id="figma-mcp"></a>

## Step 05

- **Langsung dari ide:** ceritakan ide dan hasil pertama yang ingin dilihat. Tidak perlu menyiapkan dokumen produk atau membuat file Figma. Tinjau juga dua poin di Step 03.
- **Saat iterasi:** setujui lingkup edit Figma, lalu komentari layar yang terlihat. Minta perubahan di file yang sama. Memilih satu arah visual belum berarti menyetujui semua fitur atau peluncuran. Kalau pindah sesi, berikan tautan file hanya bila belum ditemukan.

- **Sebelum — Required:** Hubungkan Figma MCP. Untuk Step 05–06, OMP hanya memakai Ardia jika bukti interaksi prototipe masih kurang. Tidak perlu membuka prototipe atau mengujinya sendiri. Paket Education juga bisa digunakan jika operasi yang diperlukan tersedia. Jika akses ditolak, berikan hanya izin yang kurang untuk membuat atau mengedit file tujuan. Periksa hak penggunaan komersial secara terpisah.
- **Jika font belum tersedia:** [unggah font berlisensi](https://help.figma.com/hc/en-us/articles/360039956894-Add-a-font-to-Figma).

<a id="sesudah-step-06-sebelum-step-07"></a>

## Step 06

- **Saat meninjau desain aplikasi baru:** telusuri 13 tahap dari pembuka sampai beranda dan bandingkan dua jalur kuis. Ubah satu jawaban dan cek apakah rekomendasi dan langkah pertama ikut berubah. Cek apakah cara menyajikan pilihan, alasan rekomendasi, dan hasil bertahap sesuai dengan produk. Hindari pola yang hanya mengganti teks dan gambar. Posisi elemen bebas dan gambar tidak wajib di setiap layar. Jika ada ilustrasi baru, pastikan asetnya berasal dari `generate_image` OMP, bukan vektor Figma. Setelah demo, geser minimal tiga ulasan dan coba navigasinya. Tiap kartu harus memperlihatkan foto profil, nama, bintang, dan kutipan. Kartu fiktif boleh dipakai langsung di aplikasi. Dari setiap kartu, pastikan pengguna melihat bagaimana jawaban membentuk rencana, lalu hasil personal, baru harga. Setelah pembelian atau pemulihan berhasil, pastikan rencana diterapkan dan langkah pertama tersedia di beranda. Hard paywall tetap tanpa tombol tutup, lewati, uji coba, atau harga harian. Pastikan opsi pemulihan pembelian dan tautan legal terlihat.
- **Jalur langsung, sebelum menyetujui:** cocokkan alur dan batas fitur dengan Product Decisions di halaman Specs. Setelah persetujuan, OMP menyimpan versi bernama. Jika akses atau penyimpanan versi gagal, lanjutkan di file yang sama setelah kendala selesai.
- **Sesudah — Required:** link file Figma. Kirim sebelum pengembangan di Step 07 jika OMP belum punya.

<a id="account-access"></a>

## Step 07

- **Sprint iOS:** setelah fondasi proyek siap, gunakan alur sprint di atas. Persetujuan produk, versi desain, QA, arsip dan rilis tetap mengikuti checkpoint masing-masing.

Setup dan pengembangan berjalan dalam satu step. Jika ada akses yang belum tersedia, lanjutkan pekerjaan yang tidak bergantung padanya.

- **Sebelum — Required:** login hanya untuk layanan yang diperlukan dan belum aktif: RevenueCat (`rc auth login`), Apple Web (`asc web auth login`), GitHub (`gh auth login`), Sentry (`sentry auth login`), PostHog (`posthog-cli login`).
- **Jika OpenASO belum aktif:** [aktifkan kembali](#openaso-mcp).

<a id="apple-keys-and-vendor"></a>

- **Sesudah — Jika diminta Apple:** [App Store Connect → Business](https://appstoreconnect.apple.com/), selesaikan item yang ditandai.
- **Sesudah app dibuat — Required:** lengkapi hanya konfigurasi [RevenueCat](https://app.revenuecat.com/) yang belum valid:
- App Store Connect API: Apps → app Apple → App Store Connect API configuration → Select existing key → pilih kunci studio yang disetujui → Save changes
  - ATAU KALO MAU BUAT BARU: **API key dan nomor vendor:** jalankan perintah `rc setup apple` dari OMP. Setujui hanya App Store Connect API key. Tolak pembuatan In-App Purchase key baru.

* **In-App Purchase key :** Apps → app Apple → In-app purchase key configuration → Select existing key → pilih kunci studio yang disetujui → Save changes.
* Balas `RC07 selesai`.

<a id="saat-step-08-menandatangani-aplikasi"></a>

## Step 08

- **Sebelum — Jika token CloudKit tidak valid:** buat Management Token untuk tim yang benar di [CloudKit Console](https://icloud.developer.apple.com/). Simpan lewat `xcrun cktool save-token --type management --force`.
- **Saat signing:** pilih Allow di Keychain hanya jika alat dan sertifikat sesuai.
- **Setelah menerima diff CloudKit:** cocokkan tim, container, dan perubahan Development → Production. Pilih Deploy Schema Changes, bukan Reset. Konfirmasi hasil ke OMP.

## Step 09

- **Saat materi App Store siap:** tinjau dan setujui versi final di Figma. Persetujuan desain tidak mencakup upload atau publikasi.

- **Sebelum — Jika sesi Cloudflare belum aktif:** `cf auth login`.
- **Sekali per studio — Untuk deploy via Biner:** simpan `CLOUDFLARE_API_TOKEN` di env studio. Batasi ke akun dan zona studio. Tanpa token, OMP memakai `cf`.
  - **Account:** Account Settings Read, Workers Scripts Edit, Email Routing Addresses Read.
  - **Zone:** Zone Read, DNS Read, Workers Routes Edit, Email Routing Rules Read.
- **Sesudah — Jika diminta:** klik tautan verifikasi penerusan email.
- **Setelah situs live — Required:** kirim email uji dari akun lain ke alamat kontak app dengan subjek dari OMP. Cek inbox tujuan, Spam, dan All Mail. Balas “masuk” atau “tidak masuk”.

## Step 10

- **Sebelum audit metadata:** biarkan [OpenASO](#openaso-mcp) terbuka. Untuk aplikasi baru dari jalur riset, tinjau ringkasan 50 locale, judul dan kata kunci lokal, serta selisih dari App Store Connect. Screenshot tetap dalam bahasa Inggris. Jika riset pasar tertentu tidak tersedia, tinjau bukti pengganti dan putuskan pengecualiannya bersama persetujuan metadata. Tidak perlu memasukkan terjemahan satu per satu. Untuk jalur langsung dari ide, tinjau bahasa utama dan bahasa lain yang disetujui serta cakupan asetnya.

- **Saat diminta:** periksa target aplikasi, versi, build, metadata, pembelian, event peluncuran, dan mode rilis. Setujui perubahan serta upload sesuai lingkupnya. Beri persetujuan eksplisit terpisah untuk pengajuan ke App Review dan otorisasi rilis sesuai mode yang dipilih. Menunggu Apple tidak memerlukan upload ulang.

- **Sebelum — Hanya jika `publish_app_privacy` aktif dan sesi Apple Web belum aktif:** `asc web auth login`, selesaikan MFA, lalu konfirmasi ke OMP.
