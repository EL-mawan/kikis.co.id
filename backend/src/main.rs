use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;
use sqlx::{postgres::PgPoolOptions, FromRow, PgPool, Postgres, Transaction};
use std::{collections::HashMap, env, net::SocketAddr, str::FromStr};
use tower_http::trace::TraceLayer;
use uuid::Uuid;

mod admin;

const SESSION_COOKIE: &str = "kikis_session";
const SESSION_SECONDS: i64 = 60 * 60 * 24 * 7;
type HmacSha256 = Hmac<Sha256>;

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) db: PgPool,
    pub(crate) auth_secret: String,
    pub(crate) secure_cookie: bool,
}

#[derive(Debug)]
pub(crate) struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self { status, message: message.into() }
    }

    pub(crate) fn bad(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    pub(crate) fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "Anda harus login terlebih dahulu")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(error: sqlx::Error) -> Self {
        tracing::error!(error = %error, "database request failed");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "Terjadi kesalahan pada server")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Session {
    pub(crate) sub: String,
    pub(crate) name: String,
    pub(crate) email: String,
    pub(crate) role: String,
    #[serde(rename = "type")]
    account_type: String,
    exp: i64,
}

#[derive(Deserialize)]
struct LoginBody {
    email: String,
    password: String,
    portal: Option<String>,
}

#[derive(Deserialize)]
struct RegisterBody {
    name: String,
    email: String,
    password: String,
    phone: Option<String>,
}

#[derive(Deserialize)]
struct CartBody {
    items: Vec<CartInput>,
}

#[derive(Clone, Deserialize)]
struct CartInput {
    #[serde(rename = "variantId")]
    variant_id: String,
    quantity: i32,
}

#[derive(FromRow)]
struct PricedVariant {
    id: String,
    #[sqlx(rename = "productId")]
    product_id: String,
    product_name: String,
    sku: String,
    barcode: String,
    size_name: Option<String>,
    color_name: Option<String>,
    color_hex: Option<String>,
    image: Option<String>,
    price: i32,
    cost_price: i32,
    stock: i32,
}

#[derive(FromRow)]
struct CatalogProduct {
    id: String,
    name: String,
    slug: String,
    description: Option<String>,
    category_name: String,
    category_slug: String,
    image: Option<String>,
    price: i32,
    max_price: i32,
    stock: i64,
    is_featured: bool,
    sizes: Vec<String>,
    colors: Vec<String>,
}

#[derive(FromRow)]
struct VoucherRow {
    id: String,
    code: String,
    name: String,
    kind: String,
    value: i32,
    min_purchase: i32,
    max_discount: Option<i32>,
    quota: i32,
    used_count: i32,
    start_date: Option<DateTime<Utc>>,
    end_date: Option<DateTime<Utc>>,
    is_active: bool,
}

#[derive(Deserialize)]
struct VoucherBody {
    code: String,
    subtotal: i32,
}

#[derive(Deserialize)]
struct CreateOrderBody {
    items: Vec<CartInput>,
    #[serde(rename = "customerName")]
    customer_name: String,
    #[serde(rename = "customerPhone")]
    customer_phone: String,
    #[serde(rename = "customerEmail")]
    customer_email: Option<String>,
    #[serde(rename = "shippingAddress")]
    shipping_address: String,
    city: String,
    province: String,
    #[serde(rename = "postalCode")]
    postal_code: Option<String>,
    #[serde(rename = "paymentMethod")]
    payment_method: String,
    #[serde(rename = "voucherCode")]
    voucher_code: Option<String>,
    note: Option<String>,
}

#[derive(Deserialize)]
struct PosBody {
    items: Vec<CartInput>,
    #[serde(rename = "discountType")]
    discount_type: Option<String>,
    #[serde(rename = "discountValue")]
    discount_value: Option<i32>,
    #[serde(rename = "paidAmount")]
    paid_amount: i32,
    #[serde(rename = "paymentMethod")]
    payment_method: Option<String>,
    #[serde(rename = "customerName")]
    customer_name: Option<String>,
    note: Option<String>,
}

pub(crate) fn new_id() -> String {
    Uuid::new_v4().simple().to_string()
}

fn sign_body(secret: &str, body: &str) -> Result<String, ApiError> {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Konfigurasi sesi tidak valid"))?;
    mac.update(body.as_bytes());
    Ok(URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()))
}

fn session_from_headers(headers: &HeaderMap, secret: &str) -> Option<Session> {
    let cookie_header = headers.get(header::COOKIE)?.to_str().ok()?;
    let token = cookie_header
        .split(';')
        .filter_map(|part| part.trim().split_once('='))
        .find_map(|(name, value)| (name == SESSION_COOKIE).then_some(value))?;
    let (body, signature) = token.split_once('.')?;
    let expected = sign_body(secret, body).ok()?;
    let actual_bytes = URL_SAFE_NO_PAD.decode(signature).ok()?;
    let expected_bytes = URL_SAFE_NO_PAD.decode(expected).ok()?;
    if actual_bytes.len() != expected_bytes.len() {
        return None;
    }
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(body.as_bytes());
    mac.verify_slice(&actual_bytes).ok()?;
    let payload: Session = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(body).ok()?).ok()?;
    (payload.exp >= Utc::now().timestamp_millis()).then_some(payload)
}

fn create_token(state: &AppState, session: &Session) -> Result<String, ApiError> {
    let body = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(session)
            .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Gagal membuat sesi"))?,
    );
    Ok(format!("{body}.{}", sign_body(&state.auth_secret, &body)?))
}

fn cookie_value(token: &str, secure: bool) -> String {
    let mut value = format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={SESSION_SECONDS}"
    );
    if secure {
        value.push_str("; Secure");
    }
    value
}

fn clear_cookie(secure: bool) -> String {
    let mut value = format!("{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0");
    if secure {
        value.push_str("; Secure");
    }
    value
}

pub(crate) fn require_staff(headers: &HeaderMap, state: &AppState, allowed: &[&str]) -> Result<Session, ApiError> {
    let session = session_from_headers(headers, &state.auth_secret).ok_or_else(ApiError::unauthorized)?;
    if session.account_type != "staff" {
        return Err(ApiError::unauthorized());
    }
    if !allowed.contains(&session.role.as_str()) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "Anda tidak memiliki akses untuk operasi ini"));
    }
    Ok(session)
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok", "service": "kikis-rust-api" }))
}

async fn login(
    State(state): State<AppState>,
    Json(body): Json<LoginBody>,
) -> Result<Response, ApiError> {
    if body.email.trim().is_empty() || body.password.is_empty() {
        return Err(ApiError::bad("Email dan kata sandi wajib diisi"));
    }
    let email = body.email.trim().to_lowercase();
    let (session, password_hash, active) = if body.portal.as_deref() == Some("customer") {
        let row = sqlx::query_as::<_, (String, String, String, bool)>(
            r#"SELECT "id", "name", "passwordHash", "isActive" FROM "Customer" WHERE "email" = $1"#,
        )
        .bind(&email)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "Email atau kata sandi salah"))?;
        (
            Session {
                sub: row.0,
                name: row.1,
                email,
                role: "CUSTOMER".into(),
                account_type: "customer".into(),
                exp: (Utc::now().timestamp() + SESSION_SECONDS) * 1000,
            },
            row.2,
            row.3,
        )
    } else {
        let row = sqlx::query_as::<_, (String, String, String, String, bool)>(
            r#"SELECT "id", "name", "passwordHash", "role", "isActive" FROM "User" WHERE "email" = $1"#,
        )
        .bind(&email)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "Email atau kata sandi salah"))?;
        (
            Session {
                sub: row.0,
                name: row.1,
                email,
                role: row.3,
                account_type: "staff".into(),
                exp: (Utc::now().timestamp() + SESSION_SECONDS) * 1000,
            },
            row.2,
            row.4,
        )
    };
    let valid = bcrypt::verify(&body.password, &password_hash)
        .map_err(|error| {
            tracing::error!(error = %error, "password verification failed");
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Gagal memverifikasi kata sandi")
        })?;
    if !active || !valid {
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "Email atau kata sandi salah"));
    }
    let token = create_token(&state, &session)?;
    let mut response = Json(json!({
        "user": { "id": session.sub, "name": session.name, "email": session.email, "role": session.role }
    }))
    .into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie_value(&token, state.secure_cookie))
            .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Gagal membuat cookie sesi"))?,
    );
    Ok(response)
}

async fn register(
    State(state): State<AppState>,
    Json(body): Json<RegisterBody>,
) -> Result<Response, ApiError> {
    let name = body.name.trim();
    let email = body.email.trim().to_lowercase();
    if name.is_empty() || email.is_empty() || body.password.len() < 8 {
        return Err(ApiError::bad("Nama, email, dan kata sandi minimal 8 karakter wajib diisi"));
    }
    let password_hash = bcrypt::hash(body.password, bcrypt::DEFAULT_COST)
        .map_err(|error| {
            tracing::error!(error = %error, "password hashing failed");
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Gagal membuat akun")
        })?;
    let id = new_id();
    let inserted = sqlx::query(
        r#"INSERT INTO "Customer" ("id", "name", "email", "phone", "passwordHash") VALUES ($1, $2, $3, $4, $5)"#,
    )
    .bind(&id)
    .bind(name)
    .bind(&email)
    .bind(body.phone)
    .bind(password_hash)
    .execute(&state.db)
    .await;
    if let Err(error) = inserted {
        if let sqlx::Error::Database(db_error) = &error {
            if db_error.code().as_deref() == Some("23505") {
                return Err(ApiError::bad("Email sudah terdaftar"));
            }
        }
        return Err(error.into());
    }
    let session = Session {
        sub: id.clone(),
        name: name.into(),
        email: email.clone(),
        role: "CUSTOMER".into(),
        account_type: "customer".into(),
        exp: (Utc::now().timestamp() + SESSION_SECONDS) * 1000,
    };
    let token = create_token(&state, &session)?;
    let mut response = (StatusCode::CREATED, Json(json!({
        "user": { "id": id, "name": name, "email": email, "role": "CUSTOMER" }
    })))
    .into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie_value(&token, state.secure_cookie))
            .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Gagal membuat cookie sesi"))?,
    );
    Ok(response)
}

async fn current_session(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let Some(session) = session_from_headers(&headers, &state.auth_secret) else {
        return Ok(Json(json!({ "user": null })));
    };
    if session.account_type == "customer" {
        let customer = sqlx::query_as::<_, (String, String, Option<String>)>(
            r#"SELECT "name", "email", "phone" FROM "Customer" WHERE "id" = $1 AND "isActive" = TRUE"#,
        )
        .bind(&session.sub)
        .fetch_optional(&state.db)
        .await?;
        let Some((name, email, phone)) = customer else {
            return Ok(Json(json!({ "user": null })));
        };
        let addresses = sqlx::query_as::<_, (String, String, String, String, bool)>(
            r#"SELECT "street", "city", "province", "postalCode", "isDefault" FROM "Address" WHERE "customerId" = $1 ORDER BY "isDefault" DESC"#,
        )
        .bind(&session.sub)
        .fetch_all(&state.db)
        .await?;
        Ok(Json(json!({
            "user": { "id": session.sub, "name": name, "email": email, "phone": phone,
                "role": "CUSTOMER", "addresses": addresses.iter().map(|a| json!({
                    "street": a.0, "city": a.1, "province": a.2, "postalCode": a.3, "isDefault": a.4
                })).collect::<Vec<_>>() }
        })))
    } else {
        let staff = sqlx::query_as::<_, (String, String, String)>(
            r#"SELECT "name", "email", "role" FROM "User" WHERE "id" = $1 AND "isActive" = TRUE"#,
        )
        .bind(&session.sub)
        .fetch_optional(&state.db)
        .await?;
        let Some((name, email, role)) = staff else {
            return Ok(Json(json!({ "user": null })));
        };
        Ok(Json(json!({ "user": { "id": session.sub, "name": name, "email": email, "role": role } })))
    }
}

async fn logout(State(state): State<AppState>) -> Result<Response, ApiError> {
    let mut response = Json(json!({ "success": true })).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&clear_cookie(state.secure_cookie))
            .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Gagal menghapus sesi"))?,
    );
    Ok(response)
}

async fn categories(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let rows = sqlx::query_as::<_, (String, String, String, Option<String>)>(
        r#"SELECT "id", "name", "slug", "description" FROM "Category" WHERE "isActive" = TRUE ORDER BY "sortOrder", "name""#,
    )
    .fetch_all(&state.db)
    .await?;
    Ok(Json(json!({ "categories": rows.iter().map(|r| json!({
        "id": r.0, "name": r.1, "slug": r.2, "description": r.3
    })).collect::<Vec<_>>() })))
}

#[derive(Deserialize)]
struct ProductQuery {
    search: Option<String>,
    category: Option<String>,
    minPrice: Option<i32>,
    maxPrice: Option<i32>,
    sort: Option<String>,
    page: Option<i64>,
    limit: Option<i64>,
    featured: Option<String>,
}

async fn products(
    State(state): State<AppState>,
    Query(params): Query<ProductQuery>,
) -> Result<Json<Value>, ApiError> {
    let search = params.search.unwrap_or_default().trim().to_lowercase();
    let category = params.category.unwrap_or_default();
    let min_price = params.minPrice.unwrap_or(0).max(0);
    let max_price = params.maxPrice.unwrap_or(0).max(0);
    let page = params.page.unwrap_or(1).max(1);
    let limit = params.limit.unwrap_or(12).clamp(1, 48);
    let sort = match params.sort.as_deref() {
        Some("price_asc") => r#"p."basePrice" ASC"#,
        Some("price_desc") => r#"p."basePrice" DESC"#,
        _ => r#"p."createdAt" DESC"#,
    };
    let sql = format!(
        r#"SELECT p."id", p."name", p."slug", p."description", c."name" AS category_name,
            c."slug" AS category_slug,
            (SELECT pi."url" FROM "ProductImage" pi WHERE pi."productId" = p."id" ORDER BY pi."sortOrder" LIMIT 1) AS image,
            COALESCE(MIN(v."price"), p."basePrice") AS price,
            COALESCE(MAX(v."price"), p."basePrice") AS max_price,
            COALESCE(SUM(i."quantity"), 0) AS stock, p."isFeatured" AS is_featured,
            COALESCE(ARRAY_AGG(DISTINCT s."name") FILTER (WHERE s."name" IS NOT NULL), ARRAY[]::TEXT[]) AS sizes,
            COALESCE(ARRAY_AGG(DISTINCT co."name") FILTER (WHERE co."name" IS NOT NULL), ARRAY[]::TEXT[]) AS colors
          FROM "Product" p JOIN "Category" c ON c."id" = p."categoryId"
          LEFT JOIN "ProductVariant" v ON v."productId" = p."id" AND v."isActive" = TRUE
          LEFT JOIN "Inventory" i ON i."variantId" = v."id"
          LEFT JOIN "Size" s ON s."id" = v."sizeId" LEFT JOIN "Color" co ON co."id" = v."colorId"
          WHERE p."isActive" = TRUE AND ($1 = '' OR LOWER(p."name") LIKE '%' || $1 || '%' OR LOWER(COALESCE(p."description", '')) LIKE '%' || $1 || '%')
            AND ($2 = '' OR c."slug" = $2) AND ($3 = FALSE OR p."isFeatured" = TRUE)
          GROUP BY p."id", c."id" ORDER BY {sort}"#
    );
    let mut rows = sqlx::query_as::<_, CatalogProduct>(&sql)
        .bind(&search)
        .bind(&category)
        .bind(params.featured.as_deref() == Some("1"))
        .fetch_all(&state.db)
        .await?;
    rows.retain(|p| (min_price == 0 || p.max_price >= min_price) && (max_price == 0 || p.price <= max_price));
    let total = rows.len() as i64;
    let start = ((page - 1) * limit) as usize;
    let result = rows.into_iter().skip(start).take(limit as usize).map(|p| json!({
        "id": p.id, "name": p.name, "slug": p.slug, "description": p.description,
        "categoryName": p.category_name, "categorySlug": p.category_slug, "image": p.image,
        "price": p.price, "maxPrice": p.max_price, "stock": p.stock,
        "inStock": p.stock > 0, "isFeatured": p.is_featured, "sizes": p.sizes, "colors": p.colors
    })).collect::<Vec<_>>();
    Ok(Json(json!({ "products": result, "total": total, "page": page, "limit": limit,
        "pages": (total + limit - 1) / limit })))
}

async fn product_detail(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let product = sqlx::query_as::<_, (String, String, String, Option<String>, String, String, i32, bool)>(
        r#"SELECT p."id", p."name", p."slug", p."description", c."name", c."slug", p."basePrice", p."isFeatured"
           FROM "Product" p JOIN "Category" c ON c."id" = p."categoryId"
           WHERE p."slug" = $1 AND p."isActive" = TRUE"#,
    )
    .bind(slug)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "Produk tidak ditemukan"))?;
    let images = sqlx::query_as::<_, (String, Option<String>)>(
        r#"SELECT "url", "altText" FROM "ProductImage" WHERE "productId" = $1 ORDER BY "sortOrder""#,
    )
    .bind(&product.0)
    .fetch_all(&state.db)
    .await?;
    let variants = fetch_priced_variants(&state.db, &[product.0.clone()], None).await?;
    let prices: Vec<i32> = variants.iter().map(|v| v.price).collect();
    let min_price = prices.iter().min().copied().unwrap_or(product.6);
    let max_price = prices.iter().max().copied().unwrap_or(product.6);
    let variant_json = variants.iter().map(|v| json!({
        "id": v.id, "sku": v.sku, "size": v.size_name, "color": v.color_name, "colorHex": v.color_hex,
        "price": v.price, "stock": v.stock,
        "label": variant_label(v)
    })).collect::<Vec<_>>();
    Ok(Json(json!({ "product": {
        "id": product.0, "name": product.1, "slug": product.2, "description": product.3,
        "categoryName": product.4, "categorySlug": product.5, "images": images.iter().map(|i| json!({"url":i.0,"alt":i.1})).collect::<Vec<_>>(),
        "price": min_price, "maxPrice": max_price, "isFeatured": product.7, "variants": variant_json
    } })))
}

async fn fetch_priced_variants(
    db: &PgPool,
    product_ids: &[String],
    variant_ids: Option<&[String]>,
) -> Result<Vec<PricedVariant>, ApiError> {
    let mut builder = sqlx::QueryBuilder::<Postgres>::new(
        r#"SELECT v."id", v."productId", p."name" AS product_name, v."sku", v."barcode",
            s."name" AS size_name, c."name" AS color_name, c."hexCode" AS color_hex,
            (SELECT pi."url" FROM "ProductImage" pi WHERE pi."productId" = p."id" ORDER BY pi."sortOrder" LIMIT 1) AS image,
            v."price", v."costPrice" AS cost_price, COALESCE(i."quantity", 0) AS stock
          FROM "ProductVariant" v JOIN "Product" p ON p."id" = v."productId"
          LEFT JOIN "Size" s ON s."id" = v."sizeId" LEFT JOIN "Color" c ON c."id" = v."colorId"
          LEFT JOIN "Inventory" i ON i."variantId" = v."id"
          WHERE p."isActive" = TRUE AND v."isActive" = TRUE AND "#,
    );
    if let Some(ids) = variant_ids {
        builder.push("v.\"id\" = ANY(");
        builder.push_bind(ids.to_vec());
        builder.push(")");
    } else {
        builder.push("v.\"productId\" = ANY(");
        builder.push_bind(product_ids.to_vec());
        builder.push(")");
    }
    let query = builder.build_query_as::<PricedVariant>();
    Ok(query.fetch_all(db).await?)
}

fn variant_label(v: &PricedVariant) -> String {
    let parts: Vec<&str> = [v.color_name.as_deref(), v.size_name.as_deref()].into_iter().flatten().collect();
    if parts.is_empty() { "Standar".into() } else { parts.join(" - ") }
}

async fn cart_validate(
    State(state): State<AppState>,
    Json(body): Json<CartBody>,
) -> Result<Json<Value>, ApiError> {
    let priced = price_cart(&state.db, &body.items, None).await?;
    Ok(Json(json!({ "items": priced.0, "subtotal": priced.1 })))
}

async fn price_cart(
    db: &PgPool,
    items: &[CartInput],
    tx: Option<&mut Transaction<'_, Postgres>>,
) -> Result<(Vec<Value>, i32), ApiError> {
    let mut quantities = HashMap::<String, i32>::new();
    for item in items {
        if item.quantity <= 0 {
            return Err(ApiError::bad("Jumlah harus berupa bilangan bulat lebih dari 0"));
        }
        let total = quantities.entry(item.variant_id.clone()).or_default();
        *total = total
            .checked_add(item.quantity)
            .ok_or_else(|| ApiError::bad("Jumlah barang terlalu besar"))?;
    }
    if quantities.is_empty() {
        return Err(ApiError::bad("Keranjang kosong"));
    }
    let ids = quantities.keys().cloned().collect::<Vec<_>>();
    let mut builder = sqlx::QueryBuilder::<Postgres>::new(
        r#"SELECT v."id", v."productId", p."name" AS product_name, v."sku", v."barcode",
            s."name" AS size_name, c."name" AS color_name, c."hexCode" AS color_hex,
            (SELECT pi."url" FROM "ProductImage" pi WHERE pi."productId" = p."id" ORDER BY pi."sortOrder" LIMIT 1) AS image,
            v."price", v."costPrice" AS cost_price, COALESCE(i."quantity", 0) AS stock
          FROM "ProductVariant" v JOIN "Product" p ON p."id" = v."productId"
          LEFT JOIN "Size" s ON s."id" = v."sizeId" LEFT JOIN "Color" c ON c."id" = v."colorId"
          LEFT JOIN "Inventory" i ON i."variantId" = v."id"
          WHERE v."id" = ANY("#,
    );
    builder.push_bind(ids.clone()).push(") AND v.\"isActive\" = TRUE AND p.\"isActive\" = TRUE");
    if tx.is_some() {
        builder.push(" FOR UPDATE OF v");
    }
    let variants = if let Some(transaction) = tx {
        builder.build_query_as::<PricedVariant>().fetch_all(&mut **transaction).await?
    } else {
        builder.build_query_as::<PricedVariant>().fetch_all(db).await?
    };
    let by_id = variants.into_iter().map(|v| (v.id.clone(), v)).collect::<HashMap<_, _>>();
    let mut priced = Vec::new();
    let mut subtotal = 0i32;
    for (id, quantity) in quantities {
        let v = by_id.get(&id).ok_or_else(|| ApiError::bad(format!("Varian tidak ditemukan atau tidak aktif: {id}")))?;
        if quantity > v.stock {
            return Err(ApiError::bad(format!(
                "Stok tidak cukup untuk {} ({}). Tersedia: {}",
                v.product_name, variant_label(v), v.stock
            )));
        }
        if v.price < 0 || v.cost_price < 0 {
            return Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Harga produk tidak valid"));
        }
        let line = v.price.checked_mul(quantity).ok_or_else(|| ApiError::bad("Total harga terlalu besar"))?;
        subtotal = subtotal.checked_add(line).ok_or_else(|| ApiError::bad("Total belanja terlalu besar"))?;
        priced.push(json!({
            "variantId": v.id, "productId": v.product_id, "productName": v.product_name,
            "variantName": variant_label(v), "sku": v.sku, "barcode": v.barcode,
            "image": v.image, "unitPrice": v.price, "unitCost": v.cost_price,
            "quantity": quantity, "subtotal": line
        }));
    }
    Ok((priced, subtotal))
}

async fn read_voucher(db: &PgPool, code: &str) -> Result<Option<VoucherRow>, ApiError> {
    Ok(sqlx::query_as::<_, VoucherRow>(
        r#"SELECT "id", "code", "name", "type" AS kind, "value", "minPurchase" AS min_purchase,
            "maxDiscount" AS max_discount, "quota", "usedCount" AS used_count,
            "startDate" AS start_date, "endDate" AS end_date, "isActive" AS is_active
          FROM "Voucher" WHERE "code" = $1"#,
    )
    .bind(code)
    .fetch_optional(db)
    .await?)
}

fn calculate_voucher(voucher: &VoucherRow, subtotal: i32) -> (bool, String, i32) {
    if !voucher.is_active { return (false, "Voucher tidak valid".into(), 0); }
    let now = Utc::now();
    if voucher.start_date.as_ref().is_some_and(|date| now < *date) { return (false, "Voucher belum aktif".into(), 0); }
    if voucher.end_date.as_ref().is_some_and(|date| now > *date) { return (false, "Voucher sudah kedaluwarsa".into(), 0); }
    if voucher.used_count >= voucher.quota { return (false, "Kuota voucher sudah habis".into(), 0); }
    if subtotal < voucher.min_purchase {
        return (false, format!("Minimal pembelian Rp {}", voucher.min_purchase), 0);
    }
    let mut discount = if voucher.kind == "PERCENT" {
        ((i64::from(subtotal) * i64::from(voucher.value)) / 100) as i32
    } else {
        voucher.value
    };
    if let Some(maximum) = voucher.max_discount { discount = discount.min(maximum); }
    (true, "Voucher berhasil diterapkan".into(), discount.min(subtotal))
}

async fn voucher_validate(
    State(state): State<AppState>,
    Json(body): Json<VoucherBody>,
) -> Result<Json<Value>, ApiError> {
    if body.subtotal < 0 {
        return Err(ApiError::bad("Subtotal tidak valid"));
    }
    let Some(voucher) = read_voucher(&state.db, body.code.trim()).await? else {
        return Ok(Json(json!({"valid":false,"message":"Voucher tidak valid","discount":0})));
    };
    let (valid, message, discount) = calculate_voucher(&voucher, body.subtotal);
    Ok(Json(json!({
        "valid": valid, "message": message, "discount": discount,
        "voucher": if valid { Some(json!({"id":voucher.id,"code":voucher.code,"name":voucher.name,"type":voucher.kind,"value":voucher.value})) } else { None }
    })))
}

#[derive(Deserialize)]
struct PosLookupQuery {
    code: Option<String>,
}

async fn pos_lookup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PosLookupQuery>,
) -> Result<Json<Value>, ApiError> {
    require_staff(&headers, &state, &["SUPER_ADMIN", "ADMIN", "CASHIER"])?;
    let code = query.code.unwrap_or_default().trim().to_lowercase();
    if code.is_empty() {
        return Ok(Json(json!({"exact":false,"results":[]})));
    }
    let rows = sqlx::query_as::<_, PricedVariant>(
        r#"SELECT v."id", v."productId", p."name" AS product_name, v."sku", v."barcode",
            s."name" AS size_name, c."name" AS color_name, c."hexCode" AS color_hex,
            (SELECT pi."url" FROM "ProductImage" pi WHERE pi."productId" = p."id" ORDER BY pi."sortOrder" LIMIT 1) AS image,
            v."price", v."costPrice" AS cost_price, COALESCE(i."quantity", 0) AS stock
          FROM "ProductVariant" v JOIN "Product" p ON p."id" = v."productId"
          LEFT JOIN "Size" s ON s."id" = v."sizeId" LEFT JOIN "Color" c ON c."id" = v."colorId"
          LEFT JOIN "Inventory" i ON i."variantId" = v."id"
          WHERE p."isActive" = TRUE AND v."isActive" = TRUE
            AND (LOWER(v."barcode") = $1 OR LOWER(v."sku") = $1 OR LOWER(p."name") LIKE '%' || $1 || '%')
          ORDER BY (LOWER(v."barcode") = $1 OR LOWER(v."sku") = $1) DESC, p."name" LIMIT 30"#,
    )
    .bind(&code)
    .fetch_all(&state.db)
    .await?;
    let exact = rows.first().is_some_and(|r| r.sku.eq_ignore_ascii_case(&code) || r.barcode.eq_ignore_ascii_case(&code));
    Ok(Json(json!({
        "exact": exact,
        "results": rows.iter().map(|v| json!({
            "variantId":v.id,"productName":v.product_name,"variantName":variant_label(v),
            "sku":v.sku,"barcode":v.barcode,"image":v.image,"price":v.price,"stock":v.stock
        })).collect::<Vec<_>>()
    })))
}

fn order_number() -> String {
    let stamp = Utc::now().format("%y%m%d%H%M%S");
    format!("KK{stamp}{}", &Uuid::new_v4().simple().to_string()[..8].to_uppercase())
}

async fn create_order(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateOrderBody>,
) -> Result<Response, ApiError> {
    let method = body.payment_method.as_str();
    if !["TRANSFER", "COD", "QRIS"].contains(&method) {
        return Err(ApiError::bad("Metode pembayaran tidak valid"));
    }
    if body.customer_name.trim().is_empty() || body.customer_phone.trim().is_empty()
        || body.shipping_address.trim().is_empty() || body.city.trim().is_empty() || body.province.trim().is_empty() {
        return Err(ApiError::bad("Data penerima dan alamat pengiriman wajib diisi"));
    }
    let session = session_from_headers(&headers, &state.auth_secret).filter(|s| s.account_type == "customer");
    let mut tx = state.db.begin().await?;
    let (items, subtotal) = price_cart(&state.db, &body.items, Some(&mut tx)).await?;
    let mut voucher_discount = 0;
    if let Some(code) = body.voucher_code.as_deref().filter(|s| !s.trim().is_empty()) {
        let voucher = sqlx::query_as::<_, VoucherRow>(
            r#"SELECT "id", "code", "name", "type" AS kind, "value", "minPurchase" AS min_purchase,
                "maxDiscount" AS max_discount, "quota", "usedCount" AS used_count,
                "startDate" AS start_date, "endDate" AS end_date, "isActive" AS is_active
              FROM "Voucher" WHERE "code" = $1 FOR UPDATE"#,
        )
        .bind(code.trim())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| ApiError::bad("Voucher tidak valid"))?;
        let (valid, message, discount) = calculate_voucher(&voucher, subtotal);
        if !valid { return Err(ApiError::bad(message)); }
        voucher_discount = discount;
        sqlx::query(r#"UPDATE "Voucher" SET "usedCount" = "usedCount" + 1 WHERE "id" = $1"#)
            .bind(&voucher.id).execute(&mut *tx).await?;
    }
    let shipping_cost = if method == "COD" { 20_000 } else { 10_000 };
    let total = subtotal
        .checked_sub(voucher_discount)
        .and_then(|amount| amount.checked_add(shipping_cost))
        .ok_or_else(|| ApiError::bad("Total pesanan terlalu besar"))?;
    let id = new_id();
    let number = order_number();
    let customer_id = session.as_ref().map(|s| s.sub.as_str());
    sqlx::query(
        r#"INSERT INTO "Order" ("id","orderNumber","customerId","customerName","customerPhone","customerEmail",
            "shippingAddress","city","province","postalCode","paymentMethod","voucherCode","subtotal",
            "voucherDiscount","shippingCost","total","note")
          VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17)"#,
    )
    .bind(&id).bind(&number).bind(customer_id).bind(body.customer_name.trim()).bind(body.customer_phone.trim())
    .bind(body.customer_email.as_deref().or(session.as_ref().map(|s| s.email.as_str())))
    .bind(body.shipping_address.trim()).bind(body.city.trim()).bind(body.province.trim()).bind(body.postal_code)
    .bind(method).bind(body.voucher_code).bind(subtotal).bind(voucher_discount).bind(shipping_cost).bind(total)
    .bind(body.note.as_deref().map(str::trim)).execute(&mut *tx).await?;
    let variants = fetch_priced_variants(&state.db, &[], Some(&items.iter().map(|i| i["variantId"].as_str().unwrap_or_default().to_owned()).collect::<Vec<_>>())).await?;
    let variant_map = variants.iter().map(|v| (v.id.as_str(), v)).collect::<HashMap<_, _>>();
    for item in &items {
        let variant_id = item["variantId"].as_str().unwrap_or_default();
        let quantity = item["quantity"].as_i64().unwrap_or(0) as i32;
        let variant = variant_map.get(variant_id).ok_or_else(|| ApiError::bad("Varian tidak ditemukan"))?;
        sqlx::query(r#"INSERT INTO "OrderItem" ("id","orderId","variantId","productName","variantName","sku","unitPrice","unitCost","quantity","subtotal")
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)"#)
            .bind(new_id()).bind(&id).bind(variant_id).bind(&variant.product_name).bind(variant_label(variant))
            .bind(&variant.sku).bind(variant.price).bind(variant.cost_price).bind(quantity)
            .bind(variant.price * quantity).execute(&mut *tx).await?;
        update_stock(&mut tx, variant_id, -quantity, "ONLINE_SALE", Some(&number), None, None).await?;
    }
    sqlx::query(r#"INSERT INTO "Payment" ("id","orderId","method","amount","status") VALUES ($1,$2,$3,$4,'PENDING')"#)
        .bind(new_id()).bind(&id).bind(method).bind(total).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(json!({
        "order":{"orderNumber":number,"status":"PENDING_PAYMENT","total":total,"subtotal":subtotal,
            "voucherDiscount":voucher_discount,"shippingCost":shipping_cost,"paymentMethod":method},
        "message":"Pesanan berhasil dibuat"
    }))).into_response())
}

pub(crate) async fn update_stock(
    tx: &mut Transaction<'_, Postgres>,
    variant_id: &str,
    delta: i32,
    kind: &str,
    reference: Option<&str>,
    note: Option<&str>,
    user_id: Option<&str>,
) -> Result<i32, ApiError> {
    sqlx::query(
        r#"INSERT INTO "Inventory" ("id","variantId","quantity","updatedAt") VALUES ($1,$2,0,NOW())
           ON CONFLICT ("variantId") DO NOTHING"#,
    )
    .bind(new_id())
    .bind(variant_id)
    .execute(&mut **tx)
    .await?;
    let current = sqlx::query_scalar::<_, i32>(
        r#"SELECT "quantity" FROM "Inventory" WHERE "variantId" = $1 FOR UPDATE"#,
    )
    .bind(variant_id)
    .fetch_optional(&mut **tx)
    .await?
    .unwrap_or(0);
    let after = current.checked_add(delta).ok_or_else(|| ApiError::bad("Jumlah stok tidak valid"))?;
    if after < 0 {
        return Err(ApiError::bad("Stok tidak cukup untuk menyelesaikan transaksi"));
    }
    sqlx::query(r#"UPDATE "Inventory" SET "quantity" = $2, "updatedAt" = NOW() WHERE "variantId" = $1"#)
        .bind(variant_id).bind(after).execute(&mut **tx).await?;
    sqlx::query(
        r#"INSERT INTO "StockMovement" ("id","variantId","type","quantity","stockBefore","stockAfter","reference","note","userId")
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)"#,
    )
    .bind(new_id()).bind(variant_id).bind(kind).bind(delta).bind(current).bind(after)
    .bind(reference).bind(note).bind(user_id).execute(&mut **tx).await?;
    Ok(after)
}

async fn customer_orders(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let session = session_from_headers(&headers, &state.auth_secret).ok_or_else(ApiError::unauthorized)?;
    if session.account_type != "customer" { return Err(ApiError::unauthorized()); }
    let rows = sqlx::query_scalar::<_, String>(
        r#"SELECT "id" FROM "Order" WHERE "customerId"=$1 ORDER BY "createdAt" DESC"#,
    )
    .bind(&session.sub).fetch_all(&state.db).await?;
    let mut orders = Vec::new();
    for id in rows {
        orders.push(order_json(&state.db, &id).await?);
    }
    Ok(Json(json!({"orders":orders})))
}

async fn order_tracking(
    State(state): State<AppState>,
    Path(number): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let id = sqlx::query_scalar::<_, String>(r#"SELECT "id" FROM "Order" WHERE "orderNumber"=$1"#)
        .bind(number).fetch_optional(&state.db).await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "Pesanan tidak ditemukan"))?;
    Ok(Json(json!({"order":order_json(&state.db,&id).await?})))
}

async fn order_json(db: &PgPool, id: &str) -> Result<Value, ApiError> {
    let row = sqlx::query_as::<_, (String,String,String,String,String,String,i32,i32,i32,i32,String,DateTime<Utc>,String,Option<String>,String,Option<String>)>(
            r#"SELECT "id","orderNumber","customerName","shippingAddress","city","province","subtotal","voucherDiscount",
              "shippingCost","total","status","createdAt","paymentMethod","note","customerPhone","customerEmail"
              FROM "Order" WHERE "id"=$1"#,
        ).bind(id).fetch_one(db).await?
    ;
    let items = sqlx::query_as::<_, (String,String,String,i32,i32,i32)>(
        r#"SELECT "productName","variantName","sku","unitPrice","quantity","subtotal" FROM "OrderItem" WHERE "orderId"=$1"#,
    ).bind(id).fetch_all(db).await?;
    let payments = sqlx::query_as::<_, (String,i32,String,Option<DateTime<Utc>>)>(
        r#"SELECT "method","amount","status","paidAt" FROM "Payment" WHERE "orderId"=$1"#,
    ).bind(id).fetch_all(db).await?;
    Ok(json!({
        "id":row.0,"orderNumber":row.1,"customerName":row.2,"shippingAddress":row.3,"city":row.4,
        "province":row.5,"subtotal":row.6,"voucherDiscount":row.7,"shippingCost":row.8,"total":row.9,
        "status":row.10,"createdAt":row.11,"paymentMethod":row.12,"note":row.13,
        "customerPhone":row.14,"customerEmail":row.15,
        "items":items.iter().map(|i|json!({"productName":i.0,"variantName":i.1,"sku":i.2,"unitPrice":i.3,"quantity":i.4,"subtotal":i.5})).collect::<Vec<_>>(),
        "payments":payments.iter().map(|p|json!({"method":p.0,"amount":p.1,"status":p.2,"paidAt":p.3})).collect::<Vec<_>>()
    }))
}

async fn pos_checkout(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<PosBody>,
) -> Result<Response, ApiError> {
    let cashier = require_staff(&headers, &state, &["SUPER_ADMIN", "ADMIN", "CASHIER"])?;
    let mut tx = state.db.begin().await?;
    let (items, subtotal) = price_cart(&state.db, &body.items, Some(&mut tx)).await?;
    let discount_type = match body.discount_type.as_deref() {
        Some("FIXED") => "FIXED",
        Some("PERCENT") => "PERCENT",
        _ => "NONE",
    };
    let discount_value = body.discount_value.unwrap_or(0).max(0);
    let discount_amount = match discount_type {
        "FIXED" => discount_value.min(subtotal),
        "PERCENT" => ((i64::from(subtotal) * i64::from(discount_value.min(100))) / 100) as i32,
        _ => 0,
    };
    let total = subtotal - discount_amount;
    if body.paid_amount < total { return Err(ApiError::bad("Jumlah pembayaran kurang dari total")); }
    let payment_method = match body.payment_method.as_deref() {
        Some("QRIS") => "QRIS", Some("DEBIT") => "DEBIT", _ => "CASH",
    };
    let id = new_id();
    let number = order_number().replace("KK", "POS");
    sqlx::query(r#"INSERT INTO "Transaction" ("id","transactionNumber","cashierId","cashierName","subtotal","discountType","discountValue","discountAmount","total","paidAmount","changeAmount","paymentMethod","customerName","note")
        VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)"#)
        .bind(&id).bind(&number).bind(&cashier.sub).bind(&cashier.name).bind(subtotal)
        .bind(discount_type).bind(if discount_type=="NONE" {0} else {discount_value})
        .bind(discount_amount).bind(total).bind(body.paid_amount).bind(body.paid_amount-total)
        .bind(payment_method).bind(body.customer_name.as_deref().map(str::trim)).bind(body.note.as_deref().map(str::trim))
        .execute(&mut *tx).await?;
    let variant_ids = items.iter().map(|item| item["variantId"].as_str().unwrap_or_default().to_owned()).collect::<Vec<_>>();
    let variants = fetch_priced_variants(&state.db, &[], Some(&variant_ids)).await?;
    let variant_map = variants.iter().map(|v| (v.id.as_str(), v)).collect::<HashMap<_, _>>();
    let mut item_response = Vec::new();
    for item in &items {
        let variant_id = item["variantId"].as_str().unwrap_or_default();
        let quantity = item["quantity"].as_i64().unwrap_or(0) as i32;
        let variant = variant_map.get(variant_id).ok_or_else(|| ApiError::bad("Varian tidak ditemukan"))?;
        let line_subtotal = variant.price * quantity;
        sqlx::query(r#"INSERT INTO "TransactionItem" ("id","transactionId","variantId","productName","variantName","sku","barcode","unitPrice","unitCost","quantity","subtotal")
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)"#)
            .bind(new_id()).bind(&id).bind(variant_id).bind(&variant.product_name).bind(variant_label(variant))
            .bind(&variant.sku).bind(&variant.barcode).bind(variant.price).bind(variant.cost_price).bind(quantity).bind(line_subtotal)
            .execute(&mut *tx).await?;
        update_stock(&mut tx, variant_id, -quantity, "POS_SALE", Some(&number), None, Some(&cashier.sub)).await?;
        item_response.push(json!({
            "productName":variant.product_name,"variantName":variant_label(variant),"sku":variant.sku,
            "barcode":variant.barcode,"unitPrice":variant.price,"quantity":quantity,"subtotal":line_subtotal
        }));
    }
    sqlx::query(r#"INSERT INTO "Payment" ("id","transactionId","method","amount","status","paidAt") VALUES ($1,$2,$3,$4,'PAID',NOW())"#)
        .bind(new_id()).bind(&id).bind(payment_method).bind(total).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(json!({
        "transaction":{"id":id,"transactionNumber":number,"cashierName":cashier.name,"subtotal":subtotal,
            "discountType":discount_type,"discountValue":if discount_type=="NONE" {0} else {discount_value},
            "discountAmount":discount_amount,"total":total,"paidAmount":body.paid_amount,
            "changeAmount":body.paid_amount-total,"paymentMethod":payment_method,"customerName":body.customer_name,
            "createdAt":Utc::now(),"items":item_response},
        "message":"Transaksi berhasil"
    }))).into_response())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(env::var("RUST_LOG").unwrap_or_else(|_| "kikis_backend=info,tower_http=info".into()))
        .init();
    let database_url = env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let auth_secret = env::var("AUTH_SECRET").expect("AUTH_SECRET must be set");
    if auth_secret.len() < 32 {
        return Err("AUTH_SECRET must contain at least 32 characters".into());
    }
    let db = PgPoolOptions::new().max_connections(10).connect(&database_url).await?;
    sqlx::raw_sql(include_str!("../migrations/0001_init.sql")).execute(&db).await?;
    let state = AppState {
        db,
        auth_secret,
        secure_cookie: env::var("COOKIE_SECURE").map(|v| v == "true").unwrap_or(false),
    };
    let app = Router::new()
        .route("/health", get(health))
        .route("/api", get(health))
        .route("/api/auth/login", post(login))
        .route("/api/auth/register", post(register))
        .route("/api/auth/me", get(current_session))
        .route("/api/auth/logout", post(logout))
        .route("/api/categories", get(categories))
        .route("/api/products", get(products))
        .route("/api/products/{slug}", get(product_detail))
        .route("/api/cart/validate", post(cart_validate))
        .route("/api/vouchers/validate", post(voucher_validate))
        .route("/api/orders", get(customer_orders).post(create_order))
        .route("/api/orders/{number}", get(order_tracking))
        .route("/api/pos/lookup", get(pos_lookup))
        .route("/api/pos/checkout", post(pos_checkout))
        .route("/api/admin/{*path}", axum::routing::any(admin::dispatch))
        .with_state(state)
        .layer(TraceLayer::new_for_http());
    let address: SocketAddr = env::var("RUST_API_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".into()).parse()?;
    let listener = tokio::net::TcpListener::bind(address).await?;
    tracing::info!(%address, "KIKIS Rust API listening");
    axum::serve(listener, app).await?;
    Ok(())
}
