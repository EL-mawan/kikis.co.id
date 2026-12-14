# KIKIS Rust API

Service Axum untuk PostgreSQL. Skema awal dibuat dari model Prisma KIKIS di
`migrations/0001_init.sql`; service menjalankan DDL tersebut saat startup dan
tidak menghapus tabel atau data yang sudah ada.

## Menjalankan

Jalankan dari folder `KIKIS WEB` agar `dotenvy` membaca `.env` proyek:

```powershell
cargo run --manifest-path backend/Cargo.toml
```

Variabel yang wajib tersedia:

- `DATABASE_URL`: URL koneksi PostgreSQL yang sama dengan aplikasi Next.js.
- `AUTH_SECRET`: rahasia sesi yang sama dengan Next.js, minimal 32 karakter.

Opsional: `RUST_API_ADDR` (default `127.0.0.1:8080`), `COOKIE_SECURE=true`
untuk HTTPS, dan `RUST_LOG` untuk tingkat log.

Health check: `GET http://127.0.0.1:8080/health`.

## Route Rust saat ini

- Auth: `POST /api/auth/login`, `POST /api/auth/register`,
  `GET /api/auth/me`, `POST /api/auth/logout`.
- Katalog: `GET /api/categories`, `GET /api/products`,
  `GET /api/products/{slug}`.
- Keranjang dan voucher: `POST /api/cart/validate`,
  `POST /api/vouchers/validate`.
- Pesanan: `POST /api/orders`, `GET /api/orders`,
  `GET /api/orders/{orderNumber}`.
- POS: `GET /api/pos/lookup`, `POST /api/pos/checkout`.
- Admin: endpoint di bawah `/api/admin/` untuk statistik, laporan, produk,
  kategori, varian, inventaris, barcode, pesanan, transaksi, pelanggan,
  voucher, pengguna, dan pengaturan toko.

Harga dan stok selalu diambil dari PostgreSQL; total dari klien tidak dipercaya.
Checkout menggabungkan item varian duplikat, memvalidasi jumlah/stok, dan
mencatat perubahan stok beserta transaksi dalam satu transaksi database.
Cookie sesi kompatibel dengan `kikis_session` milik aplikasi Next.js.

## Mengarahkan Next.js

Atur `RUST_API_URL=http://127.0.0.1:8080` di environment Next.js, kemudian
restart Next.js. Seluruh route API yang tercantum di atas, termasuk admin, akan
di-rewrite ke service Rust. Tanpa variabel tersebut, Next.js memakai route
handler lamanya.
