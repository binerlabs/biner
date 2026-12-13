# Yang perlu kamu lakukan sendiri

Workflow v23.17 — Step 9 hanya QA dan signed archive; Step 10 website/legal/support; Step 12 metadata dan upload build; Step 14 submission/release. Persetujuan upload tetap diperlukan sesuai scope, tetapi upload bukan pekerjaan manual pemilik. Apple build processing adalah proses eksternal, bukan tugas pemilik. OMP menangani delivery dan verifikasi; lanjutkan hanya pekerjaan independen yang sudah disetujui selama Apple processing.

Ikuti hanya poin yang sesuai. Tanda **-** berarti tidak ada tugas. Jangan kirim kata sandi, kode MFA, atau file kunci lewat chat.

<a id="openaso-mcp"></a>

## Step 0

**Sebelum:**

- **OpenASO, jika MCP belum aktif:** OpenASO → **Settings → MCP Server** → aktifkan **Enable MCP server**. Biarkan OpenASO tetap terbuka saat dipakai.

**Sesudah:** -

<a id="sesudah-step-06-sebelum-step-08"></a>

## Step 6

**Sebelum:** -

**Sesudah:**

- **Jika OMP belum punya ZIP desain final atau revisinya berubah:** Claude Design → buka revisi final → **Export** → simpan ZIP di luar repo → kirim lokasi file ke OMP sebelum Step 8.

<a id="account-access"></a>

## Step 7

**Sebelum:**

Login hanya ke layanan yang sesinya belum aktif dan diperlukan OMP. Kalau semuanya sudah aktif, lewati.

- **RevenueCat:** Terminal → `rc auth login` → pilih OAuth → izinkan akses di browser.
- **Apple, jika perlu sesi web:** Terminal → `asc web auth login` → masukkan kata sandi Apple → selesaikan MFA.
- **GitHub:** Terminal → `gh auth login` → ikuti petunjuk di browser.
- **Sentry:** Terminal → `sentry auth login` → buka tautan yang muncul → masukkan kode → izinkan akses.
- **PostHog:** Terminal → `posthog-cli login` → ikuti petunjuk di browser.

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
