# Checklist pemilik · v23.46

Step yang tidak tercantum: tidak ada tugas manual. Jangan kirim kata sandi, kode MFA, token, atau kunci lewat chat.

## CLI dan alat pendukung

Siapkan sesuai step, bukan semuanya di awal.

- **Workflow:** OMP (`omp`), Biner (`biner`, mulai Step 07).
- **Riset:** App Store Connect (`asc`) untuk cek portofolio, Ardia (`ardia`) untuk web interaktif lain. Pencarian publik lewat OMP.
- **PDF · Step 04:** HTML/CSS → Chrome → cek dengan Poppler. OMP menyimpan HTML, CSS, dan gambar di `PRODUCT_VISUAL_DESIGN_BRIEF.source/` untuk revisi.
- **Proyek iOS:** `git`, GitHub (`gh`), `swift`, `xcodegen`, `xcodebuild`, `xcrun simctl`, `swiftlint`. CloudKit: `xcrun cktool`.
- **Layanan app:** RevenueCat (`rc`), Sentry (`sentry`), PostHog (`posthog-cli`).
- **Website:** Node.js (`node`, `npm`), Cloudflare (`cf`). OMP menguji situs lewat Ardia CLI di tab latar baru, atau browser terisolasi jika diperlukan. Tab kerja tidak perlu ditutup.
- **MCP, bukan CLI:** OpenASO, Figma, Mobbin.

## Step 01

- **Sebelum — Required:** folder riset di OMP, `AGENTS.md`, `indiehacker.md`, `manual.md`, prompt Step 01.
- <a id="openaso-mcp"></a>**Sebelum — OpenASO:** buka app → Settings → MCP Server → Enable MCP server. Biarkan terbuka. Jika tidak tersedia, riset tetap lanjut.
- **Jika diminta:** login dan MFA di Ardia untuk sumber riset, atau pilih “lewati”.
- **Sesudah:** gunakan deskripsi fungsi dari Step 01 (misalnya “Workout Log Tracker”) untuk meminta preview satu kandidat per giliran di Step 02. Satu preview bisa terdiri dari beberapa gambar tanpa perlu diminta satu per satu. Setelah melihat ketiganya, pilih satu aplikasi. Nama aplikasi baru diusulkan dan disetujui di Step 03.

<a id="figma-mcp"></a>

## Step 05

- **Sebelum — Required:** Hubungkan Figma MCP. Paket Education juga bisa digunakan jika operasi yang diperlukan tersedia. Jika akses ditolak, berikan hanya izin yang kurang untuk membuat atau mengedit file tujuan. Periksa hak penggunaan komersial secara terpisah.
- **Jika font belum tersedia:** [unggah font berlisensi](https://help.figma.com/hc/en-us/articles/360039956894-Add-a-font-to-Figma).

<a id="sesudah-step-06-sebelum-step-08"></a>

## Step 06

- **Sesudah — Required:** link file Figma. Kirim sebelum Step 08 jika OMP belum punya.

<a id="account-access"></a>

## Step 07

- **Sebelum — Required:** login hanya untuk layanan yang diperlukan dan belum aktif: RevenueCat (`rc auth login`), Apple Web (`asc web auth login`), GitHub (`gh auth login`), Sentry (`sentry auth login`), PostHog (`posthog-cli login`).
- **Jika OpenASO belum aktif:** [aktifkan kembali](#openaso-mcp).

<a id="apple-keys-and-vendor"></a>

- **Sesudah — Jika diminta Apple:** [App Store Connect → Business](https://appstoreconnect.apple.com/), selesaikan item yang ditandai.
- **Sesudah app dibuat — Required:** lengkapi hanya konfigurasi [RevenueCat](https://app.revenuecat.com/) yang belum valid:
- App Store Connect API: Apps → app Apple → App Store Connect API configuration → Select existing key → pilih kunci studio yang disetujui → Save changes
  - ATAU KALO MAU BUAT BARU: **API key dan nomor vendor:** jalankan perintah `rc setup apple` dari OMP. Setujui hanya App Store Connect API key. Tolak pembuatan In-App Purchase key baru.

* **In-App Purchase key :** Apps → app Apple → In-app purchase key configuration → Select existing key → pilih kunci studio yang disetujui → Save changes.
* Balas `RC07 selesai`.

<a id="saat-step-09-menandatangani-aplikasi"></a>

## Step 09

- **Sebelum — Jika token CloudKit tidak valid:** buat Management Token untuk tim yang benar di [CloudKit Console](https://icloud.developer.apple.com/). Simpan lewat `xcrun cktool save-token --type management --force`.
- **Saat signing:** pilih Allow di Keychain hanya jika alat dan sertifikat sesuai.
- **Setelah menerima diff CloudKit:** cocokkan tim, container, dan perubahan Development → Production. Pilih Deploy Schema Changes, bukan Reset. Konfirmasi hasil ke OMP.

## Step 10

- **Sebelum — Jika sesi Cloudflare belum aktif:** `cf auth login`.
- **Sekali per studio — Untuk deploy via Biner:** simpan `CLOUDFLARE_API_TOKEN` di env studio. Batasi ke akun dan zona studio. Tanpa token, OMP memakai `cf`.
  - **Account:** Account Settings Read, Workers Scripts Edit, Email Routing Addresses Read.
  - **Zone:** Zone Read, DNS Read, Workers Routes Edit, Email Routing Rules Read.
- **Sesudah — Jika diminta:** klik tautan verifikasi penerusan email.
- **Setelah situs live — Required:** kirim email uji dari akun lain ke alamat kontak app dengan subjek dari OMP. Cek inbox tujuan, Spam, dan All Mail. Balas “masuk” atau “tidak masuk”.

## Step 12

- **Sebelum — Hanya jika `publish_app_privacy` aktif dan sesi Apple Web belum aktif:** `asc web auth login`, selesaikan MFA, lalu konfirmasi ke OMP.
