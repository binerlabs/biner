# Yang perlu kamu lakukan sendiri

Workflow v23.31 — Step 0–4 dikerjakan di satu chat ChatGPT web, tanpa OMP dan OpenASO; OMP baru dipakai mulai Step 5. Step 0 memberi 3–5 pilihan dan Step 1A merangkum tiga ide meski data pasar terbatas. ChatGPT merekomendasikan satu MVP yang paling mudah dibuat, menjelaskan alur utama, risiko, dan alternatifnya. Skor permintaan 0–10 membantu membandingkan ide. Kamu tetap memilih app dan menyetujui perubahan lingkup. Desain dibuat dan dibaca OMP langsung di Figma lewat Figma MCP; tidak ada export file desain. Step 9 hanya QA dan signed archive; Step 10 website/legal/support; Step 12 metadata dan upload build; Step 14 submission/release. Persetujuan upload tetap diperlukan sesuai scope, tetapi upload bukan pekerjaan manual pemilik. Apple build processing adalah proses eksternal, bukan tugas pemilik. OMP menangani delivery dan verifikasi; lanjutkan hanya pekerjaan independen yang sudah disetujui selama Apple processing.

Ikuti hanya poin yang sesuai. Tanda **-** berarti tidak ada tugas. Jangan kirim kata sandi, kode MFA, atau file kunci lewat chat.

<a id="chatgpt-web"></a>

## Step 0

**Sebelum:**

- **ChatGPT web:** buka [chatgpt.com](https://chatgpt.com/) → **New chat** → klik nama model di kotak pesan → geser reasoning ke **Medium** atau lebih tinggi, supaya browser bawaan, deep research, dan pembuatan file tersedia → tempel prompt Step 00. Pakai chat yang sama sampai Step 4; tiap step diakhiri pertanyaan "lanjut?", jawab dengan menempel prompt step berikutnya.
- **Begitu ChatGPT meminta login ke sumber riset (misalnya AppMagic, Sensor Tower, Appfigures):** klik ambil alih (take over) di browser bawaan ChatGPT → login sendiri → kembalikan kontrol ke ChatGPT. Jangan kirim kata sandi lewat chat. Kalau tidak punya akun, balas "lewati"; ChatGPT memakai sumber lain atau mencatat datanya sebagai gap. Kandidat tetap lanjut, hanya skornya yang turun.

**Sesudah:** -

## Step 4

**Sebelum:** -

**Sesudah:**

- **Setelah ChatGPT menutup sesi Step 0–4:** unduh `APP_RESEARCH_RESULT.md` ke root folder app dan `PRODUCT_VISUAL_DESIGN_BRIEF.pdf` ke `docs/` di folder yang sama → salin `AGENTS.md`, `indiehacker.md`, dan `manual.md` ke root folder itu → buka OMP di folder tersebut untuk Step 5. `MARKET_DISCOVERY.md` dan `SELECTED_APP_CONCEPT.md` cukup disimpan di Downloads sebagai cadangan.

<a id="figma-mcp"></a>

## Step 5

**Sebelum:**

- **Figma, jika OMP melaporkan Figma MCP belum terhubung:** pastikan akunmu punya seat **Full** di paket Figma Professional, Organization, atau Enterprise (paket Starter atau seat View/Collab tidak bisa mengedit file lewat MCP dan hanya dapat sekitar 20 panggilan baca per bulan) → jalankan langkah koneksi Figma MCP yang diberikan OMP → login ke Figma di browser → izinkan akses → balas OMP "Figma terhubung".
- **Jika OMP melaporkan font desain belum tersedia di Figma:** unggah file font berlisensi yang disebut OMP ke Figma sesuai panduan [Add a font to Figma](https://help.figma.com/hc/en-us/articles/360039956894-Add-a-font-to-Figma) → balas OMP.

**Sesudah:** -

<a id="sesudah-step-06-sebelum-step-08"></a>

## Step 6

**Sebelum:** -

**Sesudah:**

- **Jika sesi OMP berikutnya belum punya link file Figma:** buka file desain app di Figma → **Share** → **Copy link** → kirim link ke OMP sebelum Step 8. Tidak perlu export desain; OMP membaca versi yang sudah disetujui langsung lewat Figma MCP.

<a id="account-access"></a>

## Step 7

**Sebelum:**

Login hanya ke layanan yang sesinya belum aktif dan diperlukan OMP. Kalau semuanya sudah aktif, lewati.

- **RevenueCat:** Terminal → `rc auth login` → pilih OAuth → izinkan akses di browser.
- **Apple, jika perlu sesi web:** Terminal → `asc web auth login` → masukkan kata sandi Apple → selesaikan MFA.
- **GitHub:** Terminal → `gh auth login` → ikuti petunjuk di browser.
- **Sentry:** Terminal → `sentry auth login` → buka tautan yang muncul → masukkan kode → izinkan akses.
- **PostHog:** Terminal → `posthog-cli login` → ikuti petunjuk di browser.
- <a id="openaso-mcp"></a>**OpenASO, jika OMP melaporkan MCP belum aktif:** OpenASO → **Settings → MCP Server** → aktifkan **Enable MCP server**. Biarkan OpenASO tetap terbuka saat dipakai.

<a id="apple-keys-and-vendor"></a>

**Sesudah:**

- **Jika Apple meminta tindakan bisnis:** [App Store Connect](https://appstoreconnect.apple.com/) → **Business** → selesaikan hanya item yang ditandai.
- **Kunci Apple di RevenueCat (setelah OMP membuat aplikasinya):** lewati langkah yang slotnya sudah valid.
  1. Terminal → jalankan `rc setup apple` lengkap dari OMP → login Apple → selesaikan MFA → setujui hanya App Store Connect API key. Ini sekaligus mengisi nomor vendor. Kalau ditawari In-App Purchase key baru, tolak.
  2. [RevenueCat](https://app.revenuecat.com/) → pilih proyek → **Apps** → aplikasi Apple → **In-app purchase key configuration** → **Select existing key** → pilih **25HZN622RT** → **Save changes**.
  3. Balas OMP "RC07 selesai".

<a id="saat-step-09-menandatangani-aplikasi"></a>

## Step 9

**Sebelum:**

- **Jika app memakai CloudKit dan OMP melaporkan `cktool` belum punya token yang valid:** [CloudKit Console](https://icloud.developer.apple.com/) → pastikan tim yang benar terpilih → menu akun → **Settings** → **Tokens** → **Create Management Token** → salin token. Terminal → `xcrun cktool save-token --type management --force` → tempel token di prompt. `--force` menimpa token lama yang sudah kedaluwarsa; tanpa itu token lama tetap dipakai. Balas OMP bahwa token sudah disimpan.

**Sesudah:**

- **Begitu macOS meminta akses Keychain saat penandatanganan:** periksa nama alat dan sertifikat → klik **Allow** jika keduanya sesuai. Jangan tunggu Step 9 selesai. Kalau tidak ada permintaan, lewati.
- **Jika app memakai CloudKit, setelah OMP mengirim diff skema Development → Production:** [CloudKit Console](https://icloud.developer.apple.com/) → pilih tim dan container yang disebut OMP → **Schema** → **Deploy Schema Changes…** → cocokkan daftar perubahan dengan diff dari OMP → klik **Deploy** dan tunggu konfirmasi sukses. Jangan **Reset** environment apa pun. Balas OMP; OMP membaca balik skema Production sebelum menutup gate.

## Step 10

**Sebelum:**

- **Jika sesi Cloudflare belum aktif:** Terminal → `cf auth login` → pilih akun yang benar di browser → izinkan akses.
- **Sekali per studio, jika belum ada token deploy Cloudflare (agar OMP bisa deploy lewat Biner):** dash.cloudflare.com → My Profile → API Tokens → Create Token → Custom token → izin minimal: Account · Account Settings Read, Workers Scripts Edit, Email Routing Addresses Read; Zone · Zone Read, DNS Read, Workers Routes Edit, Email Routing Rules Read; batasi ke akun dan zona studio → simpan token sebagai `CLOUDFLARE_API_TOKEN` di shared env file studio yang sudah ada (jangan kirim lewat chat) → kabari OMP "token Cloudflare tersimpan". Kalau Biner menolak karena izin kurang, OMP menyebut izin persis yang perlu ditambahkan. Tanpa token, OMP memakai fallback `cf` langsung lewat sesi login di atas.

**Sesudah:**

- **Jika kamu menerima email verifikasi penerusan:** buka email di kotak masuk tujuan → klik tautan verifikasi → kabari OMP apakah email uji masuk.
- **Begitu situs live dan OMP meminta tes mailbox:** dari akun email yang **bukan** alamat tujuan penerusan (Gmail menyembunyikan email yang kamu kirim ke diri sendiri), kirim email ke alamat kontak app dengan subjek yang diberikan OMP → cek kotak masuk tujuan, termasuk Spam dan All Mail → balas "masuk" atau "tidak masuk".

## Step 12

**Sebelum:**

- **Hanya jika OMP menyalakan `publish_app_privacy` (App Privacy dipublikasikan lewat Biner) dan melaporkan sesi web Apple belum aktif:** Terminal → `asc web auth login` → masukkan kata sandi Apple → selesaikan MFA → balas OMP "sesi Apple aktif". Kalau opsi itu mati, lewati.

**Sesudah:** -
