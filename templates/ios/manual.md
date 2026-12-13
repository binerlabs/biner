# Yang perlu kamu lakukan sendiri

Workflow v23.12 — Step 9 hanya QA dan signed archive; Step 10 website/legal/support; Step 12 metadata dan upload build; Step 14 submission/release. Persetujuan upload tetap diperlukan sesuai scope, tetapi upload bukan pekerjaan manual pemilik. Apple build processing adalah proses eksternal, bukan tugas pemilik. OMP menangani delivery dan verifikasi; lanjutkan hanya pekerjaan independen yang sudah disetujui selama Apple processing.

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

- **Jika Apple meminta tindakan bisnis:** [App Store Connect](https://appstoreconnect.apple.com/) → **Business** → pilih badan hukum → selesaikan hanya perjanjian, pajak, atau data rekening yang ditandai.
- **Jika aplikasi memakai RevenueCat:** setelah aplikasi terdaftar di Apple dan RevenueCat, ikuti pilihan di bawah. Kalau kedua kunci sudah valid dan nomor vendor cocok, lewati semuanya.

### Kunci Apple: pilih satu tindakan per kunci

Tentukan pilihan untuk kunci IAP dan kunci App Store Connect API secara terpisah. **Jangan jalankan A dan B untuk kunci yang sama.**

| Kondisi kunci | Tindakan |
| --- | --- |
| Sudah terhubung dan valid | Lewati. |
| Sudah ada dan bisa dipilih atau diunggah, tetapi belum terhubung | **A saja.** |
| OMP memastikan kunci belum ada dan kamu menyetujui pembuatannya | **B saja.** |
| Status belum jelas, kunci tidak valid, atau file lama tidak ditemukan | **Berhenti.** Beri tahu OMP. Jangan buat atau ganti kunci dulu. |

**A. Hubungkan kunci yang sudah ada**

[RevenueCat](https://app.revenuecat.com/) → pilih proyek → **Apps** → pilih aplikasi Apple → buka bagian sesuai jenis kunci:

- **IAP:** **In-app purchase key configuration** → pilih kunci atau unggah `SubscriptionKey_….p8` → **Save**.
- **API:** **App Store Connect API** → pilih kunci atau unggah `AuthKey_….p8` → **Save**. Jika diminta, cari **Issuer ID** dan **Key ID** di [App Store Connect](https://appstoreconnect.apple.com/) → **Users and Access** → **Integrations** → **App Store Connect API** → **Team Keys**.

**B. Buat kunci baru**

Terminal → jalankan perintah lengkap `rc setup apple` dari OMP → login Apple → selesaikan MFA → konfirmasi hanya kunci yang disetujui. Tolak penggantian kunci lama. CLI langsung mengunggah kunci baru ke RevenueCat, jadi **tidak perlu lanjut ke A**.

### Nomor vendor: hanya jika belum terisi

Kalau hanya nomor vendor yang kosong, **lewati A dan B**. Kalau nomor sudah terisi tetapi berbeda, beri tahu OMP sebelum mengubahnya.

1. [App Store Connect](https://appstoreconnect.apple.com/) → **Payments and Financial Reports** → pilih badan hukum yang sesuai → salin **Vendor #**.
2. [RevenueCat](https://app.revenuecat.com/) → pilih proyek → **Apps** → pilih aplikasi Apple → **App Store Connect API** → isi **Vendor Number** → **Save**.

### Verifikasi: hanya jika OMP tidak bisa melihat statusnya

RevenueCat → buka kembali aplikasi Apple → **Check credentials** → laporkan status kunci yang diminta dan apakah nomor vendor cocok. Tidak perlu mengirim nomornya.

<a id="saat-step-09-menandatangani-aplikasi"></a>

## Step 9

**Sebelum:** -

**Sesudah:**

- **Begitu macOS meminta akses Keychain saat penandatanganan:** periksa nama alat dan sertifikat → klik **Allow** jika keduanya sesuai. Jangan tunggu Step 9 selesai. Kalau tidak ada permintaan, lewati.

## Step 10

**Sebelum:**

- **Jika sesi Cloudflare belum aktif:** Terminal → `cf auth login` → pilih akun yang benar di browser → izinkan akses.

**Sesudah:**

- **Jika kamu menerima email verifikasi penerusan:** buka email di kotak masuk tujuan → klik tautan verifikasi → kabari OMP apakah email uji masuk.
