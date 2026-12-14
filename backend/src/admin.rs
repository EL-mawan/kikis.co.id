use crate::{new_id, require_staff, update_stock, ApiError, AppState};
use axum::{
    body::to_bytes,
    extract::{Request, State},
    http::{header, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use serde_json::{json, Value};
use sqlx::{FromRow, Postgres, Transaction};
use std::{collections::HashMap, str::FromStr};

const BODY_LIMIT: usize = 1_048_576;
const ORDER_STATUSES: &[&str] = &[
    "PENDING_PAYMENT",
    "WAITING_VERIFICATION",
    "PROCESSING",
    "READY_TO_SHIP",
    "SHIPPED",
    "COMPLETED",
    "CANCELLED",
];

fn response(value: Value, status: StatusCode) -> Response {
    (status, Json(value)).into_response()
}

fn parse_int(value: Option<&Value>, default: i32) -> Result<i32, ApiError> {
    match value {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Number(number)) => number
            .as_f64()
            .filter(|n| n.is_finite())
            .map(f64::round)
            .filter(|n| *n >= f64::from(i32::MIN) && *n <= f64::from(i32::MAX))
            .map(|n| n as i32)
            .ok_or_else(|| ApiError::bad("Angka di luar rentang yang diizinkan")),
        Some(Value::String(value)) => value
            .parse::<i32>()
            .map_err(|_| ApiError::bad("Format angka tidak valid")),
        _ => Err(ApiError::bad("Format angka tidak valid")),
    }
}

fn text<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key).and_then(Value::as_str)
}

fn optional_date(value: Option<&Value>) -> Result<Option<DateTime<Utc>>, ApiError> {
    let Some(value) = value.and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if let Ok(date) = DateTime::parse_from_rfc3339(value) {
        return Ok(Some(date.with_timezone(&Utc)));
    }
    if let Ok(date) = NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        return Ok(Some(Utc.from_utc_datetime(
            &date
                .and_hms_opt(0, 0, 0)
                .ok_or_else(|| ApiError::bad("Tanggal tidak valid"))?,
        )));
    }
    Err(ApiError::bad("Format tanggal tidak valid"))
}

fn slugify(value: &str) -> String {
    let mut slug = String::new();
    let mut previous_dash = false;
    for character in value.trim().to_lowercase().chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character);
            previous_dash = false;
        } else if !slug.is_empty() && !previous_dash {
            slug.push('-');
            previous_dash = true;
        }
    }
    slug.trim_matches('-').to_owned()
}

fn query_param<'a>(query: &'a HashMap<String, String>, key: &str) -> &'a str {
    query.get(key).map(String::as_str).unwrap_or_default()
}

fn db_error(error: sqlx::Error) -> ApiError {
    if let sqlx::Error::Database(database_error) = &error {
        if database_error.code().as_deref() == Some("23505") {
            return ApiError::new(StatusCode::CONFLICT, "Nilai sudah digunakan");
        }
    }
    error.into()
}

pub(crate) async fn dispatch(
    State(state): State<AppState>,
    request: Request,
) -> Result<Response, ApiError> {
    let (parts, body_stream) = request.into_parts();
    let path = parts.uri.path().strip_prefix("/api/admin/").unwrap_or_default();
    let query = serde_urlencoded::from_str::<HashMap<String, String>>(
        parts.uri.query().unwrap_or_default(),
    )
    .map_err(|_| ApiError::bad("Parameter URL tidak valid"))?;
    let method = parts.method;
    let headers = parts.headers;
    let body_bytes = to_bytes(body_stream, BODY_LIMIT)
        .await
        .map_err(|_| ApiError::bad("Body permintaan terlalu besar"))?;
    let body = if body_bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice::<Value>(&body_bytes)
            .map_err(|_| ApiError::bad("Body JSON tidak valid"))?
    };

    let segments = path.split('/').filter(|part| !part.is_empty()).collect::<Vec<_>>();
    if segments.is_empty() {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Endpoint admin tidak ditemukan"));
    }
    let is_users_mutation = segments.first() == Some(&"users") && method != Method::GET;
    let allowed = if is_users_mutation {
        &["SUPER_ADMIN"][..]
    } else if matches!(segments[0], "settings" | "variants-meta") && method == Method::GET {
        &["SUPER_ADMIN", "ADMIN", "CASHIER"][..]
    } else {
        &["SUPER_ADMIN", "ADMIN"][..]
    };
    let session = require_staff(&headers, &state, allowed)?;
    dispatch_route(&state, &session.sub, &segments, &method, &query, &body).await
}

async fn dispatch_route(
    state: &AppState,
    user_id: &str,
    segments: &[&str],
    method: &Method,
    query: &HashMap<String, String>,
    body: &Value,
) -> Result<Response, ApiError> {
    let resource = segments[0];
    let id = segments.get(1).copied();
    let method = method.as_str();
    match (resource, id, method) {
        ("categories", None, "GET") => categories_list(state).await,
        ("categories", None, "POST") => categories_create(state, body).await,
        ("categories", Some(id), "PUT") => categories_update(state, id, body).await,
        ("categories", Some(id), "DELETE") => categories_delete(state, id).await,
        ("variants-meta", None, "GET") => variants_meta(state).await,
        ("settings", None, "GET") => settings_get(state).await,
        ("settings", None, "PUT") => settings_update(state, body).await,
        ("vouchers", None, "GET") => vouchers_list(state).await,
        ("vouchers", None, "POST") => vouchers_create(state, body).await,
        ("vouchers", Some(id), "PUT") => vouchers_update(state, id, body).await,
        ("vouchers", Some(id), "DELETE") => vouchers_delete(state, id).await,
        ("inventory", None, "GET") => inventory_list(state, query).await,
        ("inventory", None, "POST") => inventory_adjust(state, user_id, body).await,
        ("barcodes", None, "GET") => barcodes_list(state, query).await,
        ("barcodes", None, "POST") => barcode_regenerate(state, body).await,
        ("users", None, "GET") => users_list(state).await,
        ("users", None, "POST") => users_create(state, body).await,
        ("users", Some(id), "PUT") => users_update(state, id, body).await,
        ("users", Some(id), "DELETE") => users_delete(state, user_id, id).await,
        ("customers", None, "GET") => customers_list(state, query).await,
        ("transactions", None, "GET") => transactions_list(state, query).await,
        ("orders", None, "GET") => orders_list(state, query).await,
        ("orders", Some(id), "PATCH") => orders_update(state, user_id, id, body).await,
        ("products", None, "GET") => products_list(state, query).await,
        ("products", None, "POST") => products_create(state, body).await,
        ("products", Some(id), "GET") => product_get(state, id).await,
        ("products", Some(id), "PUT") => product_update(state, id, body).await,
        ("products", Some(id), "DELETE") => product_delete(state, id).await,
        ("variants", Some(id), "PUT") => variant_update(state, id, body).await,
        ("variants", Some(id), "DELETE") => variant_delete(state, id).await,
        ("stats", None, "GET") => stats_get(state, query).await,
        ("reports", None, "GET") => reports_get(state, query).await,
        _ => Err(ApiError::new(StatusCode::NOT_FOUND, "Endpoint admin tidak ditemukan")),
    }
}

async fn categories_list(state: &AppState) -> Result<Response, ApiError> {
    let rows = sqlx::query_as::<_, (String, String, String, Option<String>, bool, i32, DateTime<Utc>, DateTime<Utc>, i64)>(
        r#"SELECT c."id",c."name",c."slug",c."description",c."isActive",c."sortOrder",c."createdAt",c."updatedAt",
            COUNT(p."id") AS "productCount"
          FROM "Category" c LEFT JOIN "Product" p ON p."categoryId"=c."id"
          GROUP BY c."id" ORDER BY c."sortOrder",c."name""#,
    )
    .fetch_all(&state.db)
    .await?;
    let categories = rows.iter().map(|r| json!({
        "id":r.0,"name":r.1,"slug":r.2,"description":r.3,"isActive":r.4,"sortOrder":r.5,
        "createdAt":r.6,"updatedAt":r.7,"productCount":r.8
    })).collect::<Vec<_>>();
    Ok(response(json!({"categories":categories}), StatusCode::OK))
}

async fn categories_create(state: &AppState, body: &Value) -> Result<Response, ApiError> {
    let name = text(body, "name").unwrap_or_default().trim();
    if name.is_empty() {
        return Err(ApiError::bad("Nama kategori wajib diisi"));
    }
    let slug = slugify(name);
    if slug.is_empty() {
        return Err(ApiError::bad("Nama kategori tidak valid"));
    }
    let id = new_id();
    let description = text(body, "description").map(str::trim).filter(|s| !s.is_empty());
    let sort_order = parse_int(body.get("sortOrder"), 0)?;
    let created = sqlx::query_as::<_, (String, String, String, Option<String>, bool, i32, DateTime<Utc>, DateTime<Utc>)>(
        r#"INSERT INTO "Category" ("id","name","slug","description","sortOrder")
          VALUES ($1,$2,$3,$4,$5)
          RETURNING "id","name","slug","description","isActive","sortOrder","createdAt","updatedAt""#,
    )
    .bind(id).bind(name).bind(slug).bind(description).bind(sort_order)
    .fetch_one(&state.db).await.map_err(db_error)?;
    Ok(response(json!({"category":{
        "id":created.0,"name":created.1,"slug":created.2,"description":created.3,
        "isActive":created.4,"sortOrder":created.5,"createdAt":created.6,"updatedAt":created.7
    },"message":"Kategori berhasil dibuat"}), StatusCode::CREATED))
}

async fn categories_update(state: &AppState, id: &str, body: &Value) -> Result<Response, ApiError> {
    let existing = sqlx::query_as::<_, (String, String, Option<String>, bool, i32)>(
        r#"SELECT "name","slug","description","isActive","sortOrder" FROM "Category" WHERE "id"=$1"#,
    ).bind(id).fetch_optional(&state.db).await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "Kategori tidak ditemukan"))?;
    let name = text(body, "name").map(str::trim).filter(|v| !v.is_empty()).unwrap_or(&existing.0);
    let description = if body.get("description").is_some() {
        text(body, "description").map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
    } else { existing.2 };
    let active = body.get("isActive").and_then(Value::as_bool).unwrap_or(existing.3);
    let sort_order = if body.get("sortOrder").is_some() { parse_int(body.get("sortOrder"), existing.4)? } else { existing.4 };
    let slug = if body.get("name").is_some() { slugify(name) } else { existing.1 };
    let row = sqlx::query_as::<_, (String,String,String,Option<String>,bool,i32,DateTime<Utc>,DateTime<Utc>)>(
        r#"UPDATE "Category" SET "name"=$2,"slug"=$3,"description"=$4,"isActive"=$5,"sortOrder"=$6,"updatedAt"=NOW()
          WHERE "id"=$1 RETURNING "id","name","slug","description","isActive","sortOrder","createdAt","updatedAt""#,
    ).bind(id).bind(name).bind(slug).bind(description).bind(active).bind(sort_order)
        .fetch_one(&state.db).await.map_err(db_error)?;
    Ok(response(json!({"category":{
        "id":row.0,"name":row.1,"slug":row.2,"description":row.3,"isActive":row.4,
        "sortOrder":row.5,"createdAt":row.6,"updatedAt":row.7
    },"message":"Kategori berhasil diperbarui"}), StatusCode::OK))
}

async fn categories_delete(state: &AppState, id: &str) -> Result<Response, ApiError> {
    let count = sqlx::query_scalar::<_, i64>(r#"SELECT COUNT(*) FROM "Product" WHERE "categoryId"=$1"#)
        .bind(id).fetch_one(&state.db).await?;
    if count > 0 {
        return Err(ApiError::bad(format!("Kategori masih memiliki {count} produk, tidak dapat dihapus")));
    }
    let result = sqlx::query(r#"DELETE FROM "Category" WHERE "id"=$1"#).bind(id).execute(&state.db).await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Kategori tidak ditemukan"));
    }
    Ok(response(json!({"message":"Kategori berhasil dihapus"}), StatusCode::OK))
}

async fn variants_meta(state: &AppState) -> Result<Response, ApiError> {
    let sizes = sqlx::query_as::<_, (String,String,i32)>(
        r#"SELECT "id","name","sortOrder" FROM "Size" ORDER BY "sortOrder""#,
    ).fetch_all(&state.db).await?;
    let colors = sqlx::query_as::<_, (String,String,String)>(
        r#"SELECT "id","name","hexCode" FROM "Color" ORDER BY "name""#,
    ).fetch_all(&state.db).await?;
    Ok(response(json!({
        "sizes":sizes.iter().map(|r|json!({"id":r.0,"name":r.1,"sortOrder":r.2})).collect::<Vec<_>>(),
        "colors":colors.iter().map(|r|json!({"id":r.0,"name":r.1,"hexCode":r.2})).collect::<Vec<_>>()
    }),StatusCode::OK))
}

async fn settings_get(state: &AppState) -> Result<Response, ApiError> {
    sqlx::query(r#"INSERT INTO "StoreSetting" ("id") VALUES ('main') ON CONFLICT ("id") DO NOTHING"#)
        .execute(&state.db).await?;
    let settings = sqlx::query_as::<_, (String,String,String,String,String,String,Option<String>,DateTime<Utc>,DateTime<Utc>)>(
        r#"SELECT "storeName","tagline","address","phone","email","receiptFooter","logoUrl","createdAt","updatedAt"
          FROM "StoreSetting" WHERE "id"='main'"#,
    ).fetch_one(&state.db).await?;
    Ok(response(json!({"settings":{
        "id":"main","storeName":settings.0,"tagline":settings.1,"address":settings.2,
        "phone":settings.3,"email":settings.4,"receiptFooter":settings.5,"logoUrl":settings.6,
        "createdAt":settings.7,"updatedAt":settings.8
    }}),StatusCode::OK))
}

async fn settings_update(state: &AppState, body: &Value) -> Result<Response, ApiError> {
    let fields = ["storeName","tagline","address","phone","email","receiptFooter","logoUrl"];
    let current = sqlx::query_as::<_, (String,String,String,String,String,String,Option<String>)>(
        r#"SELECT "storeName","tagline","address","phone","email","receiptFooter","logoUrl"
          FROM "StoreSetting" WHERE "id"='main'"#,
    ).fetch_optional(&state.db).await?;
    let defaults = ("KIKIS".to_owned(),"Style Made Simple.".to_owned(),String::new(),String::new(),String::new(),
        "Terima kasih telah berbelanja di KIKIS".to_owned(),None::<String>);
    let old = current.as_ref().unwrap_or(&defaults);
    let logo_url=if body.get(fields[6]).is_some(){
        body.get(fields[6]).and_then(Value::as_str).map(str::to_owned)
    }else{old.6.clone()};
    let values = [
        body.get(fields[0]).and_then(Value::as_str).unwrap_or(&old.0).to_owned(),
        body.get(fields[1]).and_then(Value::as_str).unwrap_or(&old.1).to_owned(),
        body.get(fields[2]).and_then(Value::as_str).unwrap_or(&old.2).to_owned(),
        body.get(fields[3]).and_then(Value::as_str).unwrap_or(&old.3).to_owned(),
        body.get(fields[4]).and_then(Value::as_str).unwrap_or(&old.4).to_owned(),
        body.get(fields[5]).and_then(Value::as_str).unwrap_or(&old.5).to_owned(),
        logo_url,
    ];
    let row = sqlx::query_as::<_, (String,String,String,String,String,String,Option<String>,DateTime<Utc>,DateTime<Utc>)>(
        r#"INSERT INTO "StoreSetting" ("id","storeName","tagline","address","phone","email","receiptFooter","logoUrl")
          VALUES ('main',$1,$2,$3,$4,$5,$6,$7)
          ON CONFLICT ("id") DO UPDATE SET "storeName"=$1,"tagline"=$2,"address"=$3,"phone"=$4,
            "email"=$5,"receiptFooter"=$6,"logoUrl"=$7,"updatedAt"=NOW()
          RETURNING "storeName","tagline","address","phone","email","receiptFooter","logoUrl","createdAt","updatedAt""#,
    ).bind(&values[0]).bind(&values[1]).bind(&values[2]).bind(&values[3]).bind(&values[4])
        .bind(&values[5]).bind(&values[6]).fetch_one(&state.db).await?;
    Ok(response(json!({"settings":{
        "id":"main","storeName":row.0,"tagline":row.1,"address":row.2,"phone":row.3,
        "email":row.4,"receiptFooter":row.5,"logoUrl":row.6,"createdAt":row.7,"updatedAt":row.8
    },"message":"Pengaturan berhasil disimpan"}),StatusCode::OK))
}

#[derive(FromRow)]
struct AdminVoucher {
    id:String, code:String, name:String, kind:String, value:i32, min_purchase:i32,
    max_discount:Option<i32>, quota:i32, used_count:i32, start_date:Option<DateTime<Utc>>,
    end_date:Option<DateTime<Utc>>, active:bool, created_at:DateTime<Utc>,
}

async fn vouchers_list(state: &AppState) -> Result<Response, ApiError> {
    let rows = sqlx::query_as::<_, AdminVoucher>(
        r#"SELECT "id","code","name","type" AS kind,"value","minPurchase" AS min_purchase,
            "maxDiscount" AS max_discount,"quota","usedCount" AS used_count,"startDate" AS start_date,
            "endDate" AS end_date,"isActive" AS active,"createdAt" AS created_at
          FROM "Voucher" ORDER BY "createdAt" DESC"#,
    ).fetch_all(&state.db).await?;
    Ok(response(json!({"vouchers":rows.iter().map(voucher_json).collect::<Vec<_>>()}),StatusCode::OK))
}

fn voucher_json(v: &AdminVoucher) -> Value {
    json!({"id":v.id,"code":v.code,"name":v.name,"type":v.kind,"value":v.value,
        "minPurchase":v.min_purchase,"maxDiscount":v.max_discount,"quota":v.quota,
        "usedCount":v.used_count,"startDate":v.start_date,"endDate":v.end_date,
        "isActive":v.active,"createdAt":v.created_at})
}

async fn vouchers_create(state: &AppState, body: &Value) -> Result<Response, ApiError> {
    let code = text(body,"code").unwrap_or_default().trim().to_uppercase();
    let name = text(body,"name").unwrap_or_default().trim();
    let kind = text(body,"type").unwrap_or_default();
    let value = parse_int(body.get("value"),0)?;
    if code.is_empty() { return Err(ApiError::bad("Kode voucher wajib diisi")); }
    if name.is_empty() { return Err(ApiError::bad("Nama voucher wajib diisi")); }
    if !["FIXED","PERCENT"].contains(&kind) { return Err(ApiError::bad("Tipe voucher tidak valid")); }
    if value <= 0 { return Err(ApiError::bad("Nilai voucher harus lebih dari 0")); }
    if kind=="PERCENT" && value>100 { return Err(ApiError::bad("Persentase maksimal 100")); }
    let min_purchase=parse_int(body.get("minPurchase"),0)?;
    let max_discount=if body.get("maxDiscount").map_or(true,Value::is_null) {None} else {Some(parse_int(body.get("maxDiscount"),0)?)};
    let quota=parse_int(body.get("quota"),100)?;
    if min_purchase<0 || quota<0 || max_discount.is_some_and(|x|x<0) {return Err(ApiError::bad("Nilai voucher tidak valid"));}
    let start=optional_date(body.get("startDate"))?;
    let end=optional_date(body.get("endDate"))?;
    let row=sqlx::query_as::<_,AdminVoucher>(
        r#"INSERT INTO "Voucher" ("id","code","name","type","value","minPurchase","maxDiscount","quota","startDate","endDate")
          VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
          RETURNING "id","code","name","type" AS kind,"value","minPurchase" AS min_purchase,
            "maxDiscount" AS max_discount,"quota","usedCount" AS used_count,"startDate" AS start_date,
            "endDate" AS end_date,"isActive" AS active,"createdAt" AS created_at"#,
    ).bind(new_id()).bind(code).bind(name).bind(kind).bind(value).bind(min_purchase).bind(max_discount)
        .bind(quota).bind(start).bind(end).fetch_one(&state.db).await.map_err(db_error)?;
    Ok(response(json!({"voucher":voucher_json(&row),"message":"Voucher berhasil dibuat"}),StatusCode::CREATED))
}

async fn vouchers_update(state:&AppState,id:&str,body:&Value)->Result<Response,ApiError>{
    let old=sqlx::query_as::<_,AdminVoucher>(
        r#"SELECT "id","code","name","type" AS kind,"value","minPurchase" AS min_purchase,
          "maxDiscount" AS max_discount,"quota","usedCount" AS used_count,"startDate" AS start_date,
          "endDate" AS end_date,"isActive" AS active,"createdAt" AS created_at FROM "Voucher" WHERE "id"=$1"#,
    ).bind(id).fetch_optional(&state.db).await?.ok_or_else(||ApiError::new(StatusCode::NOT_FOUND,"Voucher tidak ditemukan"))?;
    let name=text(body,"name").filter(|s|!s.trim().is_empty()).unwrap_or(&old.name);
    let kind=text(body,"type").unwrap_or(&old.kind);
    if !["FIXED","PERCENT"].contains(&kind){return Err(ApiError::bad("Tipe voucher tidak valid"));}
    let value=parse_int(body.get("value"),old.value)?;
    if value<=0 || (kind=="PERCENT"&&value>100){return Err(ApiError::bad("Nilai voucher tidak valid"));}
    let min_purchase=parse_int(body.get("minPurchase"),old.min_purchase)?;
    let max_discount=if body.get("maxDiscount").is_some(){if body["maxDiscount"].is_null(){None}else{Some(parse_int(body.get("maxDiscount"),0)?)}}
        else{old.max_discount};
    let quota=parse_int(body.get("quota"),old.quota)?;
    let start=if body.get("startDate").is_some(){optional_date(body.get("startDate"))?}else{old.start_date};
    let end=if body.get("endDate").is_some(){optional_date(body.get("endDate"))?}else{old.end_date};
    let active=body.get("isActive").and_then(Value::as_bool).unwrap_or(old.active);
    let row=sqlx::query_as::<_,AdminVoucher>(
        r#"UPDATE "Voucher" SET "name"=$2,"type"=$3,"value"=$4,"minPurchase"=$5,"maxDiscount"=$6,
          "quota"=$7,"startDate"=$8,"endDate"=$9,"isActive"=$10
          WHERE "id"=$1 RETURNING "id","code","name","type" AS kind,"value","minPurchase" AS min_purchase,
            "maxDiscount" AS max_discount,"quota","usedCount" AS used_count,"startDate" AS start_date,
            "endDate" AS end_date,"isActive" AS active,"createdAt" AS created_at"#,
    ).bind(id).bind(name).bind(kind).bind(value).bind(min_purchase).bind(max_discount).bind(quota)
        .bind(start).bind(end).bind(active).fetch_one(&state.db).await?;
    Ok(response(json!({"voucher":voucher_json(&row),"message":"Voucher berhasil diperbarui"}),StatusCode::OK))
}

async fn vouchers_delete(state:&AppState,id:&str)->Result<Response,ApiError>{
    let code=sqlx::query_scalar::<_,String>(r#"SELECT "code" FROM "Voucher" WHERE "id"=$1"#)
        .bind(id).fetch_optional(&state.db).await?.ok_or_else(||ApiError::new(StatusCode::NOT_FOUND,"Voucher tidak ditemukan"))?;
    let used=sqlx::query_scalar::<_,bool>(r#"SELECT EXISTS(SELECT 1 FROM "Order" WHERE "voucherCode"=$1)"#)
        .bind(&code).fetch_one(&state.db).await?;
    if used{
        sqlx::query(r#"UPDATE "Voucher" SET "isActive"=FALSE WHERE "id"=$1"#).bind(id).execute(&state.db).await?;
        return Ok(response(json!({"message":"Voucher pernah digunakan, dinonaktifkan"}),StatusCode::OK));
    }
    sqlx::query(r#"DELETE FROM "Voucher" WHERE "id"=$1"#).bind(id).execute(&state.db).await?;
    Ok(response(json!({"message":"Voucher berhasil dihapus"}),StatusCode::OK))
}

#[derive(FromRow)]
struct AdminInventory {
    variant_id:String, product_name:String, product_active:bool, sku:String, barcode:String,
    size_name:Option<String>, color_name:Option<String>, quantity:i32, min_stock:i32,
    cost_price:i32, updated_at:DateTime<Utc>,
}

fn variant_name(color:Option<&str>,size:Option<&str>)->String{
    [color,size].into_iter().flatten().collect::<Vec<_>>().join(" - ")
}

fn movement_label(kind:&str)->&str{
    match kind{
        "PURCHASE"=>"Pembelian","POS_SALE"=>"Penjualan POS","ONLINE_SALE"=>"Penjualan Online",
        "CUSTOMER_RETURN"=>"Retur Pelanggan","STOCK_ADJUSTMENT"=>"Penyesuaian Stok",
        "DAMAGED"=>"Barang Rusak","STOCK_OPNAME"=>"Stok Opname",other=>other,
    }
}

async fn inventory_list(state:&AppState,query:&HashMap<String,String>)->Result<Response,ApiError>{
    let search=query_param(query,"search");
    let rows=sqlx::query_as::<_,AdminInventory>(
        r#"SELECT v."id" AS variant_id,p."name" AS product_name,p."isActive" AS product_active,
          v."sku",v."barcode",s."name" AS size_name,c."name" AS color_name,
          i."quantity",i."minStock" AS min_stock,v."costPrice" AS cost_price,i."updatedAt" AS updated_at
          FROM "Inventory" i JOIN "ProductVariant" v ON v."id"=i."variantId"
          JOIN "Product" p ON p."id"=v."productId"
          LEFT JOIN "Size" s ON s."id"=v."sizeId" LEFT JOIN "Color" c ON c."id"=v."colorId"
          WHERE ($1='' OR p."name" ILIKE '%'||$1||'%' OR v."sku" ILIKE '%'||$1||'%' OR v."barcode" ILIKE '%'||$1||'%')
          ORDER BY i."quantity",i."updatedAt" DESC"#,
    ).bind(search).fetch_all(&state.db).await?;
    let active=rows.iter().filter(|r|r.product_active).collect::<Vec<_>>();
    let low_only=query_param(query,"lowStock")=="1";
    let inventories=active.iter().filter(|r|!low_only||r.quantity<=r.min_stock).map(|r|json!({
        "variantId":r.variant_id,"productName":r.product_name,"variantName":variant_name(r.color_name.as_deref(),r.size_name.as_deref()),
        "sku":r.sku,"barcode":r.barcode,"quantity":r.quantity,"minStock":r.min_stock,
        "isLow":r.quantity<=r.min_stock,"updatedAt":r.updated_at
    })).collect::<Vec<_>>();
    let low_count=active.iter().filter(|r|r.quantity<=r.min_stock).count();
    let total_value:i64=active.iter().map(|r|i64::from(r.quantity)*i64::from(r.cost_price)).sum();
    let movements=sqlx::query_as::<_,(String,String,String,String,Option<String>,Option<String>,i32,i32,i32,Option<String>,Option<String>,DateTime<Utc>,Option<String>)>(
        r#"SELECT m."id",p."name",v."sku",m."type",c."name",s."name",m."quantity",m."stockBefore",
          m."stockAfter",m."reference",m."note",m."createdAt",u."name"
          FROM "StockMovement" m JOIN "ProductVariant" v ON v."id"=m."variantId"
          JOIN "Product" p ON p."id"=v."productId" LEFT JOIN "Color" c ON c."id"=v."colorId"
          LEFT JOIN "Size" s ON s."id"=v."sizeId" LEFT JOIN "User" u ON u."id"=m."userId"
          ORDER BY m."createdAt" DESC LIMIT 50"#,
    ).fetch_all(&state.db).await?;
    let movement_json=movements.iter().map(|m|json!({
        "id":m.0,"productName":m.1,"variantName":variant_name(m.4.as_deref(),m.5.as_deref()),
        "sku":m.2,"type":m.3,"typeLabel":movement_label(&m.3),"quantity":m.6,
        "stockBefore":m.7,"stockAfter":m.8,"reference":m.9,"note":m.10,
        "userName":m.12,"createdAt":m.11
    })).collect::<Vec<_>>();
    Ok(response(json!({"inventories":inventories,"lowStockCount":low_count,
        "totalValue":total_value,"movements":movement_json}),StatusCode::OK))
}

async fn inventory_adjust(state:&AppState,user_id:&str,body:&Value)->Result<Response,ApiError>{
    let variant_id=text(body,"variantId").filter(|s|!s.trim().is_empty())
        .ok_or_else(||ApiError::bad("Varian wajib dipilih"))?;
    let kind=text(body,"type").unwrap_or_default();
    let allowed=["PURCHASE","CUSTOMER_RETURN","STOCK_ADJUSTMENT","DAMAGED","STOCK_OPNAME"];
    if !allowed.contains(&kind){return Err(ApiError::bad("Tipe pergerakan stok tidak valid"));}
    let mut tx=state.db.begin().await?;
    if kind=="STOCK_OPNAME"{
        let target=parse_int(body.get("fixedQuantity"),-1)?;
        if target<0{return Err(ApiError::bad("Jumlah hasil hitung fisik wajib diisi untuk stok opname"));}
        sqlx::query(r#"INSERT INTO "Inventory" ("id","variantId","quantity") VALUES ($1,$2,0) ON CONFLICT ("variantId") DO NOTHING"#)
            .bind(new_id()).bind(variant_id).execute(&mut *tx).await?;
        let current=sqlx::query_scalar::<_,i32>(r#"SELECT "quantity" FROM "Inventory" WHERE "variantId"=$1 FOR UPDATE"#)
            .bind(variant_id).fetch_one(&mut *tx).await?;
        update_stock(&mut tx,variant_id,target-current,"STOCK_OPNAME",None,
            Some(text(body,"note").filter(|s|!s.trim().is_empty()).unwrap_or("Penyesuaian stok opname")),Some(user_id)).await?;
    }else{
        let quantity=parse_int(body.get("quantity"),0)?;
        if quantity<=0{return Err(ApiError::bad("Jumlah harus lebih dari 0"));}
        let delta=if kind=="DAMAGED"{-quantity}else{quantity};
        update_stock(&mut tx,variant_id,delta,kind,None,
            Some(text(body,"note").filter(|s|!s.trim().is_empty()).unwrap_or(movement_label(kind))),Some(user_id)).await?;
    }
    tx.commit().await?;
    let message=if kind=="STOCK_OPNAME"{"Stok opname berhasil disimpan"}else{"Stok berhasil diperbarui"};
    Ok(response(json!({"message":message}),StatusCode::OK))
}

async fn barcodes_list(state:&AppState,query:&HashMap<String,String>)->Result<Response,ApiError>{
    let search=query_param(query,"search");
    let rows=sqlx::query_as::<_,(String,String,String,String,bool,bool,Option<String>,Option<String>,Option<i32>,i32)>(
        r#"SELECT v."id",v."sku",v."barcode",p."name",v."isActive",p."isActive",
          (SELECT pi."url" FROM "ProductImage" pi WHERE pi."productId"=p."id" ORDER BY pi."sortOrder" LIMIT 1),
          c."name",i."quantity",v."price"
          FROM "ProductVariant" v JOIN "Product" p ON p."id"=v."productId"
          LEFT JOIN "Color" c ON c."id"=v."colorId" LEFT JOIN "Inventory" i ON i."variantId"=v."id"
          WHERE ($1='' OR v."barcode" ILIKE '%'||$1||'%' OR v."sku" ILIKE '%'||$1||'%' OR p."name" ILIKE '%'||$1||'%')
          ORDER BY v."createdAt" DESC"#,
    ).bind(search).fetch_all(&state.db).await?;
    let mut variants=Vec::with_capacity(rows.len());
    for r in rows{
        let size=sqlx::query_scalar::<_,String>(r#"SELECT s."name" FROM "ProductVariant" v LEFT JOIN "Size" s ON s."id"=v."sizeId" WHERE v."id"=$1"#)
            .bind(&r.0).fetch_optional(&state.db).await?;
        variants.push(json!({"id":r.0,"sku":r.1,"barcode":r.2,"productName":r.3,
            "isActive":r.4,"productActive":r.5,"image":r.6,
            "stock":r.8.unwrap_or(0),"price":r.9,
            "variantName":variant_name(r.7.as_deref(),size.as_deref())}));
    }
    Ok(response(json!({"variants":variants}),StatusCode::OK))
}

async fn barcode_regenerate(state:&AppState,body:&Value)->Result<Response,ApiError>{
    let variant_id=text(body,"variantId").filter(|s|!s.is_empty()).ok_or_else(||ApiError::bad("Varian wajib dipilih"))?;
    for _ in 0..50{
        let number=Uuid::new_v4().as_u128()%9_000_000_000+1_000_000_000;
        let barcode=format!("899{number}");
        let updated=sqlx::query_as::<_,(String,String,String,i32,i32)>(
            r#"UPDATE "ProductVariant" SET "barcode"=$2,"updatedAt"=NOW() WHERE "id"=$1
              AND NOT EXISTS(SELECT 1 FROM "ProductVariant" WHERE "barcode"=$2)
              RETURNING "id","sku","barcode","price","costPrice""#,
        ).bind(variant_id).bind(&barcode).fetch_optional(&state.db).await.map_err(db_error)?;
        if let Some(row)=updated{
            return Ok(response(json!({"variant":{"id":row.0,"sku":row.1,"barcode":row.2,"price":row.3,"costPrice":row.4},
                "message":"Barcode berhasil diperbarui"}),StatusCode::OK));
        }
        let exists=sqlx::query_scalar::<_,bool>(r#"SELECT EXISTS(SELECT 1 FROM "ProductVariant" WHERE "id"=$1)"#)
            .bind(variant_id).fetch_one(&state.db).await?;
        if !exists{return Err(ApiError::new(StatusCode::NOT_FOUND,"Varian tidak ditemukan"));}
    }
    Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR,"Gagal membuat barcode unik, coba lagi"))
}

fn pagination(query:&HashMap<String,String>,default_limit:i64)->Result<(i64,i64),ApiError>{
    let page=query_param(query,"page").parse::<i64>().unwrap_or(1).max(1);
    let limit=query_param(query,"limit").parse::<i64>().unwrap_or(default_limit).clamp(1,100);
    Ok((page,limit))
}

async fn users_list(state:&AppState)->Result<Response,ApiError>{
    let rows=sqlx::query_as::<_,(String,String,String,String,bool,DateTime<Utc>,i64)>(
        r#"SELECT u."id",u."name",u."email",u."role",u."isActive",u."createdAt",COUNT(t."id")
          FROM "User" u LEFT JOIN "Transaction" t ON t."cashierId"=u."id"
          GROUP BY u."id" ORDER BY u."createdAt""#,
    ).fetch_all(&state.db).await?;
    Ok(response(json!({"users":rows.iter().map(|u|json!({
        "id":u.0,"name":u.1,"email":u.2,"role":u.3,"isActive":u.4,
        "createdAt":u.5,"transactionCount":u.6
    })).collect::<Vec<_>>()}),StatusCode::OK))
}

async fn users_create(state:&AppState,body:&Value)->Result<Response,ApiError>{
    let name=text(body,"name").unwrap_or_default().trim();
    let email=text(body,"email").unwrap_or_default().trim().to_lowercase();
    let password=text(body,"password").unwrap_or_default();
    let role=text(body,"role").unwrap_or_default();
    if name.is_empty()||email.is_empty()||password.is_empty(){return Err(ApiError::bad("Nama, email, dan kata sandi wajib diisi"));}
    if !["SUPER_ADMIN","ADMIN","CASHIER"].contains(&role){return Err(ApiError::bad("Role tidak valid"));}
    if password.len()<6{return Err(ApiError::bad("Kata sandi minimal 6 karakter"));}
    let hash=bcrypt::hash(password,10).map_err(|error|{
        tracing::error!(error=%error,"password hashing failed");
        ApiError::new(StatusCode::INTERNAL_SERVER_ERROR,"Gagal membuat pengguna")
    })?;
    let row=sqlx::query_as::<_,(String,String,String,String,bool,DateTime<Utc>)>(
        r#"INSERT INTO "User" ("id","name","email","passwordHash","role")
          VALUES ($1,$2,$3,$4,$5) RETURNING "id","name","email","role","isActive","createdAt""#,
    ).bind(new_id()).bind(name).bind(email).bind(hash).bind(role)
        .fetch_one(&state.db).await.map_err(db_error)?;
    Ok(response(json!({"user":{"id":row.0,"name":row.1,"email":row.2,"role":row.3,"isActive":row.4,"createdAt":row.5},
        "message":"Pengguna berhasil ditambahkan"}),StatusCode::CREATED))
}

async fn users_update(state:&AppState,id:&str,body:&Value)->Result<Response,ApiError>{
    let old=sqlx::query_as::<_,(String,String,String,bool)>(
        r#"SELECT "name","email","role","isActive" FROM "User" WHERE "id"=$1"#,
    ).bind(id).fetch_optional(&state.db).await?.ok_or_else(||ApiError::new(StatusCode::NOT_FOUND,"Pengguna tidak ditemukan"))?;
    let name=text(body,"name").filter(|s|!s.trim().is_empty()).unwrap_or(&old.0);
    let role=text(body,"role").filter(|r|["SUPER_ADMIN","ADMIN","CASHIER"].contains(r)).unwrap_or(&old.2);
    let active=body.get("isActive").and_then(Value::as_bool).unwrap_or(old.3);
    let hash=if let Some(password)=text(body,"password").filter(|p|!p.is_empty()){
        if password.len()<6{return Err(ApiError::bad("Kata sandi minimal 6 karakter"));}
        Some(bcrypt::hash(password,10).map_err(|error|{
            tracing::error!(error=%error,"password hashing failed");
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR,"Gagal memperbarui kata sandi")
        })?)
    }else{None};
    let row=sqlx::query_as::<_,(String,String,String,String,bool)>(
        r#"UPDATE "User" SET "name"=$2,"role"=$3,"isActive"=$4,
          "passwordHash"=COALESCE($5,"passwordHash"),"updatedAt"=NOW()
          WHERE "id"=$1 RETURNING "id","name","email","role","isActive""#,
    ).bind(id).bind(name).bind(role).bind(active).bind(hash).fetch_one(&state.db).await?;
    Ok(response(json!({"user":{"id":row.0,"name":row.1,"email":row.2,"role":row.3,"isActive":row.4},
        "message":"Pengguna berhasil diperbarui"}),StatusCode::OK))
}

async fn users_delete(state:&AppState,actor:&str,id:&str)->Result<Response,ApiError>{
    if id==actor{return Err(ApiError::bad("Tidak dapat menonaktifkan akun sendiri"));}
    let name=sqlx::query_scalar::<_,String>(r#"UPDATE "User" SET "isActive"=FALSE,"updatedAt"=NOW()
        WHERE "id"=$1 RETURNING "name""#).bind(id).fetch_optional(&state.db).await?
        .ok_or_else(||ApiError::new(StatusCode::NOT_FOUND,"Pengguna tidak ditemukan"))?;
    Ok(response(json!({"message":format!("Pengguna {name} dinonaktifkan")}),StatusCode::OK))
}

async fn customers_list(state:&AppState,query:&HashMap<String,String>)->Result<Response,ApiError>{
    let search=query_param(query,"search");
    let (page,limit)=pagination(query,20)?;
    let rows=sqlx::query_as::<_,(String,String,String,Option<String>,bool,DateTime<Utc>,i64,Option<i32>,Option<DateTime<Utc>>,Option<String>)>(
        r#"SELECT c."id",c."name",c."email",c."phone",c."isActive",c."createdAt",COUNT(DISTINCT o."id"),
            (SELECT last_order."total" FROM "Order" last_order WHERE last_order."customerId"=c."id" ORDER BY last_order."createdAt" DESC LIMIT 1),
            (SELECT last_order."createdAt" FROM "Order" last_order WHERE last_order."customerId"=c."id" ORDER BY last_order."createdAt" DESC LIMIT 1),
            (SELECT last_order."orderNumber" FROM "Order" last_order WHERE last_order."customerId"=c."id" ORDER BY last_order."createdAt" DESC LIMIT 1)
          FROM "Customer" c LEFT JOIN "Order" o ON o."customerId"=c."id"
          WHERE ($1='' OR c."name" ILIKE '%'||$1||'%' OR c."email" ILIKE '%'||$1||'%' OR COALESCE(c."phone",'') ILIKE '%'||$1||'%')
          GROUP BY c."id" ORDER BY c."createdAt" DESC LIMIT $2 OFFSET $3"#,
    ).bind(search).bind(limit).bind((page-1)*limit).fetch_all(&state.db).await?;
    let total=sqlx::query_scalar::<_,i64>(
        r#"SELECT COUNT(*) FROM "Customer" c WHERE ($1='' OR c."name" ILIKE '%'||$1||'%' OR c."email" ILIKE '%'||$1||'%' OR COALESCE(c."phone",'') ILIKE '%'||$1||'%')"#,
    ).bind(search).fetch_one(&state.db).await?;
    Ok(response(json!({"customers":rows.iter().map(|c|json!({
        "id":c.0,"name":c.1,"email":c.2,"phone":c.3,"isActive":c.4,"createdAt":c.5,
        "orderCount":c.6,"lastOrder":if let (Some(total),Some(created),Some(number))=(c.7,c.8,c.9.as_ref()){
            Some(json!({"total":total,"createdAt":created,"orderNumber":number}))
        }else{None}
    })).collect::<Vec<_>>(),"total":total,"page":page,"limit":limit,"pages":(total+limit-1)/limit}),StatusCode::OK))
}

async fn transactions_list(state:&AppState,query:&HashMap<String,String>)->Result<Response,ApiError>{
    let search=query_param(query,"search");
    let (page,limit)=pagination(query,20)?;
    let from=optional_query_date(query_param(query,"from"),false);
    let to=optional_query_date(query_param(query,"to"),true);
    let rows=sqlx::query_as::<_,(String,String,String,Option<String>,i32,String,i32,i32,i32,i32,String,Option<String>,DateTime<Utc>)>(
        r#"SELECT t."id",t."transactionNumber",t."cashierName",t."customerName",t."subtotal",t."discountType",
            t."discountValue",t."discountAmount",t."total",t."paidAmount",t."paymentMethod",t."note",t."createdAt"
          FROM "Transaction" t WHERE ($1='' OR t."transactionNumber" ILIKE '%'||$1||'%' OR t."cashierName" ILIKE '%'||$1||'%' OR COALESCE(t."customerName",'') ILIKE '%'||$1||'%')
            AND ($2::timestamptz IS NULL OR t."createdAt">=$2) AND ($3::timestamptz IS NULL OR t."createdAt"<=$3)
          ORDER BY t."createdAt" DESC LIMIT $4 OFFSET $5"#,
    ).bind(search).bind(from).bind(to).bind(limit).bind((page-1)*limit).fetch_all(&state.db).await?;
    let total=sqlx::query_scalar::<_,i64>(
        r#"SELECT COUNT(*) FROM "Transaction" t WHERE ($1='' OR t."transactionNumber" ILIKE '%'||$1||'%' OR t."cashierName" ILIKE '%'||$1||'%' OR COALESCE(t."customerName",'') ILIKE '%'||$1||'%')
          AND ($2::timestamptz IS NULL OR t."createdAt">=$2) AND ($3::timestamptz IS NULL OR t."createdAt"<=$3)"#,
    ).bind(search).bind(from).bind(to).fetch_one(&state.db).await?;
    let totals=sqlx::query_as::<_,(Option<i64>,Option<i64>)>(
        r#"SELECT COALESCE(SUM(t."total"),0),COALESCE(SUM(t."discountAmount"),0) FROM "Transaction" t
          WHERE ($1='' OR t."transactionNumber" ILIKE '%'||$1||'%' OR t."cashierName" ILIKE '%'||$1||'%' OR COALESCE(t."customerName",'') ILIKE '%'||$1||'%')
            AND ($2::timestamptz IS NULL OR t."createdAt">=$2) AND ($3::timestamptz IS NULL OR t."createdAt"<=$3)"#,
    ).bind(search).bind(from).bind(to).fetch_one(&state.db).await?;
    let mut transactions=Vec::new();
    for r in rows{
        let items=sqlx::query_as::<_,(String,String,String,String,i32,i32,i32,i32)>(
            r#"SELECT "productName","variantName","sku","barcode","unitPrice","unitCost","quantity","subtotal"
              FROM "TransactionItem" WHERE "transactionId"=$1"#,
        ).bind(&r.0).fetch_all(&state.db).await?;
        transactions.push(json!({"id":r.0,"transactionNumber":r.1,"cashierName":r.2,"customerName":r.3,
            "subtotal":r.4,"discountType":r.5,"discountValue":r.6,"discountAmount":r.7,"total":r.8,
            "paidAmount":r.9,"paymentMethod":r.10,"note":r.11,"createdAt":r.12,
            "items":items.iter().map(|i|json!({"productName":i.0,"variantName":i.1,"sku":i.2,"barcode":i.3,
                "unitPrice":i.4,"unitCost":i.5,"quantity":i.6,"subtotal":i.7})).collect::<Vec<_>>()}));
    }
    Ok(response(json!({"transactions":transactions,"total":total,"page":page,"limit":limit,
        "pages":(total+limit-1)/limit,"summary":{"totalRevenue":totals.0.unwrap_or(0),
        "totalDiscount":totals.1.unwrap_or(0),"count":total}}),StatusCode::OK))
}

fn optional_query_date(value:&str,end:bool)->Option<DateTime<Utc>>{
    if value.is_empty(){return None;}
    if let Ok(date)=DateTime::parse_from_rfc3339(value){return Some(date.with_timezone(&Utc));}
    let date=NaiveDate::parse_from_str(value,"%Y-%m-%d").ok()?;
    let time=if end{date.and_hms_milli_opt(23,59,59,999)?}else{date.and_hms_opt(0,0,0)?};
    Some(Utc.from_utc_datetime(&time)-chrono::Duration::hours(7))
}

fn jakarta_midnight(date:NaiveDate)->Result<DateTime<Utc>,ApiError>{
    let local=date.and_hms_opt(0,0,0).ok_or_else(||ApiError::bad("Tanggal tidak valid"))?;
    Ok(Utc.from_utc_datetime(&(local-Duration::hours(7))))
}

fn jakarta_end(date:NaiveDate)->Result<DateTime<Utc>,ApiError>{
    let local=date.and_hms_milli_opt(23,59,59,999).ok_or_else(||ApiError::bad("Tanggal tidak valid"))?;
    Ok(Utc.from_utc_datetime(&(local-Duration::hours(7))))
}

fn stats_range(query:&HashMap<String,String>)->Result<(DateTime<Utc>,DateTime<Utc>,String),ApiError>{
    let now=Utc::now();
    let today=(now+Duration::hours(7)).date_naive();
    let range=query_param(query,"range");
    match range{
        "custom"=>{
            let start=query_param(query,"from").parse::<NaiveDate>().ok().map(jakarta_midnight).transpose()?
                .unwrap_or(jakarta_midnight(today)?);
            let mut end=query_param(query,"to").parse::<NaiveDate>().ok().map(jakarta_end).transpose()?
                .unwrap_or(jakarta_end(today)?);
            if end<start{end=start+Duration::days(1)-Duration::milliseconds(1);}
            Ok((start,end,"Kustom".into()))
        }
        "yesterday"=>{
            let date=today-Duration::days(1);
            Ok((jakarta_midnight(date)?,jakarta_end(date)?,"Kemarin".into()))
        }
        "week"=>{
            let start=jakarta_midnight(today-Duration::days(6))?;
            Ok((start,now,"7 Hari Terakhir".into()))
        }
        "month"=>{
            let start=jakarta_midnight(today-Duration::days(29))?;
            Ok((start,now,"30 Hari Terakhir".into()))
        }
        _=>Ok((jakarta_midnight(today)?,now,"Hari Ini".into())),
    }
}

async fn stats_get(state:&AppState,query:&HashMap<String,String>)->Result<Response,ApiError>{
    let (start,end,label)=stats_range(query)?;
    let previous_start=start-(end-start);
    let pos=sqlx::query_as::<_,(i32,i32,String,DateTime<Utc>)>(
        r#"SELECT "subtotal","total","paymentMethod","createdAt" FROM "Transaction"
          WHERE "createdAt">=$1 AND "createdAt"<=$2"#,
    ).bind(start).bind(end).fetch_all(&state.db).await?;
    let online=sqlx::query_as::<_,(String,i32,DateTime<Utc>)>(
        r#"SELECT "id","total","createdAt" FROM "Order" WHERE "createdAt">=$1 AND "createdAt"<=$2 AND "status"<>'CANCELLED'"#,
    ).bind(start).bind(end).fetch_all(&state.db).await?;
    let pos_revenue:i64=pos.iter().map(|r|i64::from(r.1)).sum();
    let online_revenue:i64=online.iter().map(|r|i64::from(r.1)).sum();
    let net_sales=pos_revenue+online_revenue;
    let prev_pos=sqlx::query_scalar::<_,i64>(r#"SELECT COALESCE(SUM("total"),0) FROM "Transaction" WHERE "createdAt">=$1 AND "createdAt"<$2"#)
        .bind(previous_start).bind(start).fetch_one(&state.db).await?;
    let prev_online=sqlx::query_scalar::<_,i64>(r#"SELECT COALESCE(SUM("total"),0) FROM "Order" WHERE "createdAt">=$1 AND "createdAt"<$2 AND "status"<>'CANCELLED'"#)
        .bind(previous_start).bind(start).fetch_one(&state.db).await?;
    let previous=prev_pos+prev_online;
    let growth=if previous>0{Some(((net_sales-previous)*100/previous) as i32)}else{None};
    let new_customers=sqlx::query_scalar::<_,i64>(r#"SELECT COUNT(*) FROM "Customer" WHERE "createdAt">=$1 AND "createdAt"<=$2"#)
        .bind(start).bind(end).fetch_one(&state.db).await?;
    let inventory_value=sqlx::query_scalar::<_,i64>(
        r#"SELECT COALESCE(SUM(i."quantity"*v."costPrice"),0) FROM "Inventory" i JOIN "ProductVariant" v ON v."id"=i."variantId""#,
    ).fetch_one(&state.db).await?;
    let low=sqlx::query_as::<_,(String,String,String,Option<String>,Option<String>,i32,i32)>(
        r#"SELECT v."id",p."name",v."sku",c."name",s."name",i."quantity",i."minStock"
          FROM "Inventory" i JOIN "ProductVariant" v ON v."id"=i."variantId" JOIN "Product" p ON p."id"=v."productId"
          LEFT JOIN "Color" c ON c."id"=v."colorId" LEFT JOIN "Size" s ON s."id"=v."sizeId"
          WHERE i."quantity"<=5 ORDER BY i."quantity" LIMIT 10"#,
    ).fetch_all(&state.db).await?;

    let pos_items=sqlx::query_as::<_,(String,String,String,i32,i32,i32)>(
        r#"SELECT ti."productName",COALESCE(c."name",'Lainnya'),ti."sku",ti."quantity",ti."subtotal",ti."unitCost"
          FROM "TransactionItem" ti JOIN "Transaction" t ON t."id"=ti."transactionId"
          LEFT JOIN "ProductVariant" v ON v."id"=ti."variantId" LEFT JOIN "Product" p ON p."id"=v."productId"
          LEFT JOIN "Category" c ON c."id"=p."categoryId" WHERE t."createdAt">=$1 AND t."createdAt"<=$2"#,
    ).bind(start).bind(end).fetch_all(&state.db).await?;
    let online_items=sqlx::query_as::<_,(String,String,String,i32,i32,i32)>(
        r#"SELECT oi."productName",COALESCE(c."name",'Lainnya'),oi."sku",oi."quantity",oi."subtotal",oi."unitCost"
          FROM "OrderItem" oi JOIN "Order" o ON o."id"=oi."orderId"
          LEFT JOIN "ProductVariant" v ON v."id"=oi."variantId" LEFT JOIN "Product" p ON p."id"=v."productId"
          LEFT JOIN "Category" c ON c."id"=p."categoryId"
          WHERE o."createdAt">=$1 AND o."createdAt"<=$2 AND o."status"<>'CANCELLED'"#,
    ).bind(start).bind(end).fetch_all(&state.db).await?;
    let cogs:i64=pos_items.iter().chain(online_items.iter()).map(|i|i64::from(i.5)*i64::from(i.3)).sum();
    let gross_profit=net_sales-cogs;
    let mut trend=HashMap::<String,(i64,i64)>::new();
    let days=((end-start).num_days()+1).clamp(1,366) as usize;
    for day in 0..days{
        let date=(start+Duration::days(day as i64)+Duration::hours(7)).format("%Y-%m-%d").to_string();
        trend.insert(date,(0,0));
    }
    for item in &pos{
        let key=(item.3+Duration::hours(7)).format("%Y-%m-%d").to_string();
        if let Some(value)=trend.get_mut(&key){value.0+=i64::from(item.1);}
    }
    for item in &online{
        let key=(item.2+Duration::hours(7)).format("%Y-%m-%d").to_string();
        if let Some(value)=trend.get_mut(&key){value.1+=i64::from(item.1);}
    }
    let mut cat=HashMap::<String,i64>::new();
    let mut top=HashMap::<String,(i64,i64)>::new();
    for item in pos_items.iter().chain(online_items.iter()){
        *cat.entry(item.1.clone()).or_default()+=i64::from(item.4);
        let entry=top.entry(item.0.clone()).or_default();
        entry.0+=i64::from(item.3);
        entry.1+=i64::from(item.4);
    }
    let mut categories=cat.into_iter().map(|(name,value)|json!({"name":name,"value":value})).collect::<Vec<_>>();
    categories.sort_by(|a,b|b["value"].as_i64().cmp(&a["value"].as_i64()));
    let mut products=top.into_iter().map(|(name,(qty,revenue))|json!({"name":name,"qty":qty,"revenue":revenue})).collect::<Vec<_>>();
    products.sort_by(|a,b|b["qty"].as_i64().cmp(&a["qty"].as_i64()));
    products.truncate(8);
    let mut methods=HashMap::<String,i64>::new();
    for item in &pos{*methods.entry(item.2.clone()).or_default()+=i64::from(item.1);}
    let by_payment=methods.into_iter().map(|(name,value)|json!({"name":name,"value":value})).collect::<Vec<_>>();
    let mut hourly=(0..24).map(|h|(format!("{h:02}"),0i64)).collect::<HashMap<_,_>>();
    for item in &pos{
        let hour=(item.3+Duration::hours(7)).format("%H").to_string();
        *hourly.entry(hour).or_default()+=i64::from(item.1);
    }
    let hours=(0..24).map(|h|{
        let hour=format!("{h:02}");
        json!({"hour":format!("{hour}:00"),"value":hourly.get(&hour).copied().unwrap_or(0)})
    }).collect::<Vec<_>>();
    let mut sales_trend=trend.into_iter().map(|(date,(pos,online))|json!({"date":date,"pos":pos,"online":online,"total":pos+online}))
        .collect::<Vec<_>>();
    sales_trend.sort_by(|a,b|a["date"].as_str().cmp(&b["date"].as_str()));
    let count=pos.len()+online.len();
    Ok(response(json!({
        "range":{"label":label,"start":start,"end":end},
        "kpis":{"netSales":net_sales,"posRevenue":pos_revenue,"onlineRevenue":online_revenue,
            "grossProfit":gross_profit,"grossMargin":if net_sales>0{gross_profit*100/net_sales}else{0},
            "transactionCount":pos.len(),"onlineOrderCount":online.len(),"newCustomers":new_customers,
            "avgTransaction":if count>0{net_sales/count as i64}else{0},"inventoryValue":inventory_value,"revenueGrowth":growth},
        "lowStock":low.iter().map(|i|json!({"variantId":i.0,"productName":i.1,
            "variantName":variant_name(i.3.as_deref(),i.4.as_deref()),"sku":i.2,"quantity":i.5,"minStock":i.6})).collect::<Vec<_>>(),
        "charts":{"salesTrend":sales_trend,"byCategory":categories,"topProducts":products,
            "byPaymentMethod":by_payment,"hourlySales":hours}
    }),StatusCode::OK))
}

async fn reports_get(state:&AppState,query:&HashMap<String,String>)->Result<Response,ApiError>{
    let kind=if query_param(query,"type").is_empty(){"sales"}else{query_param(query,"type")};
    let valid=["sales","products","inventory","transactions","orders","customers","profit","lowstock","movements","cashier"];
    if !valid.contains(&kind){return Err(ApiError::bad("Tipe laporan tidak valid"));}
    let from=optional_query_date(query_param(query,"from"),false)
        .unwrap_or_else(||Utc::now()-Duration::days(30));
    let to=optional_query_date(query_param(query,"to"),true).unwrap_or_else(Utc::now);
    let mut rows:Vec<Value>=Vec::new();
    match kind{
        "sales"=>{
            let pos=sqlx::query_as::<_,(DateTime<Utc>,i32)>(
                r#"SELECT "createdAt","total" FROM "Transaction" WHERE "createdAt">=$1 AND "createdAt"<=$2"#,
            ).bind(from).bind(to).fetch_all(&state.db).await?;
            let online=sqlx::query_as::<_,(DateTime<Utc>,i32)>(
                r#"SELECT "createdAt","total" FROM "Order" WHERE "createdAt">=$1 AND "createdAt"<=$2 AND "status"<>'CANCELLED'"#,
            ).bind(from).bind(to).fetch_all(&state.db).await?;
            let mut days=HashMap::<String,(i64,i64)>::new();
            for (date,total) in pos{days.entry((date+Duration::hours(7)).format("%Y-%m-%d").to_string()).or_default().0+=i64::from(total);}
            for (date,total) in online{days.entry((date+Duration::hours(7)).format("%Y-%m-%d").to_string()).or_default().1+=i64::from(total);}
            let mut entries=days.into_iter().collect::<Vec<_>>();
            entries.sort_by(|a,b|a.0.cmp(&b.0));
            rows=entries.into_iter().map(|(date,(pos,online))|json!({"Tanggal":date,
                "Penjualan POS":pos,"Penjualan Online":online,"Total":pos+online})).collect();
        }
        "products"=>{
            let items=sqlx::query_as::<_,(String,String,String,i32,i32,i32)>(
                r#"SELECT ti."productName",COALESCE(c."name",'-'),ti."sku",ti."quantity",ti."subtotal",ti."unitCost"
                  FROM "TransactionItem" ti JOIN "Transaction" t ON t."id"=ti."transactionId"
                  LEFT JOIN "ProductVariant" v ON v."id"=ti."variantId" LEFT JOIN "Product" p ON p."id"=v."productId"
                  LEFT JOIN "Category" c ON c."id"=p."categoryId" WHERE t."createdAt">=$1 AND t."createdAt"<=$2
                  UNION ALL
                  SELECT oi."productName",COALESCE(c."name",'-'),oi."sku",oi."quantity",oi."subtotal",oi."unitCost"
                  FROM "OrderItem" oi JOIN "Order" o ON o."id"=oi."orderId"
                  LEFT JOIN "ProductVariant" v ON v."id"=oi."variantId" LEFT JOIN "Product" p ON p."id"=v."productId"
                  LEFT JOIN "Category" c ON c."id"=p."categoryId"
                  WHERE o."createdAt">=$1 AND o."createdAt"<=$2 AND o."status"<>'CANCELLED'"#,
            ).bind(from).bind(to).fetch_all(&state.db).await?;
            let mut grouped=HashMap::<String,(String,String,String,i64,i64,i64)>::new();
            for item in items{
                let key=format!("{}||{}",item.0,item.2);
                let entry=grouped.entry(key).or_insert((item.0.clone(),item.1.clone(),item.2.clone(),0,0,0));
                entry.3+=i64::from(item.3);entry.4+=i64::from(item.4);entry.5+=i64::from(item.5)*i64::from(item.3);
            }
            let mut grouped=grouped.into_values().collect::<Vec<_>>();
            grouped.sort_by(|a,b|b.3.cmp(&a.3));
            rows=grouped.into_iter().map(|r|json!({"Produk":r.0,"Kategori":r.1,"SKU":r.2,"Jumlah":r.3,
                "Pendapatan":r.4,"HPP":r.5,"Laba":r.4-r.5})).collect();
        }
        "inventory"=>{
            let list=sqlx::query_as::<_,(String,String,Option<String>,Option<String>,String,String,i32,i32,i32)>(
                r#"SELECT p."name",c."name",co."name",s."name",v."sku",v."barcode",i."quantity",i."minStock",v."costPrice"
                  FROM "Inventory" i JOIN "ProductVariant" v ON v."id"=i."variantId" JOIN "Product" p ON p."id"=v."productId"
                  JOIN "Category" c ON c."id"=p."categoryId" LEFT JOIN "Color" co ON co."id"=v."colorId"
                  LEFT JOIN "Size" s ON s."id"=v."sizeId" WHERE p."isActive"=TRUE"#,
            ).fetch_all(&state.db).await?;
            rows=list.iter().map(|r|json!({"Produk":r.0,"Varian":variant_name(r.2.as_deref(),r.3.as_deref()),
                "SKU":r.4,"Barcode":r.5,"Stok":r.6,"Stok Minimum":r.7,
                "Nilai Modal":i64::from(r.6)*i64::from(r.8),"Kategori":r.1})).collect();
        }
        "transactions"=>{
            let list=sqlx::query_as::<_,(String,DateTime<Utc>,String,Option<String>,i32,i32,i32,i32,i32,String)>(
                r#"SELECT "transactionNumber","createdAt","cashierName","customerName","subtotal","discountAmount",
                  "total","paidAmount","changeAmount","paymentMethod" FROM "Transaction"
                  WHERE "createdAt">=$1 AND "createdAt"<=$2 ORDER BY "createdAt" DESC"#,
            ).bind(from).bind(to).fetch_all(&state.db).await?;
            for r in list{
                let count=sqlx::query_scalar::<_,i64>(r#"SELECT COUNT(*) FROM "TransactionItem" WHERE "transactionId"=(SELECT "id" FROM "Transaction" WHERE "transactionNumber"=$1)"#)
                    .bind(&r.0).fetch_one(&state.db).await?;
                rows.push(json!({"No Transaksi":r.0,"Tanggal":r.1,"Kasir":r.2,"Pelanggan":r.3.unwrap_or_else(||"-".into()),
                    "Subtotal":r.4,"Diskon":r.5,"Total":r.6,"Dibayar":r.7,"Kembalian":r.8,"Metode":r.9,"Jumlah Item":count}));
            }
        }
        "orders"=>{
            let list=sqlx::query_as::<_,(String,DateTime<Utc>,String,String,i32,i32,i32,i32,String)>(
                r#"SELECT "orderNumber","createdAt","customerName","status","subtotal","voucherDiscount","shippingCost","total","paymentMethod"
                  FROM "Order" WHERE "createdAt">=$1 AND "createdAt"<=$2 ORDER BY "createdAt" DESC"#,
            ).bind(from).bind(to).fetch_all(&state.db).await?;
            for r in list{
                let count=sqlx::query_scalar::<_,i64>(r#"SELECT COUNT(*) FROM "OrderItem" WHERE "orderId"=(SELECT "id" FROM "Order" WHERE "orderNumber"=$1)"#)
                    .bind(&r.0).fetch_one(&state.db).await?;
                rows.push(json!({"No Pesanan":r.0,"Tanggal":r.1,"Pelanggan":r.2,"Status":r.3,"Metode":r.8,
                    "Subtotal":r.4,"Diskon Voucher":r.5,"Ongkir":r.6,"Total":r.7,"Jumlah Item":count}));
            }
        }
        "customers"=>{
            let list=sqlx::query_as::<_,(String,String,Option<String>,DateTime<Utc>,i64,i64)>(
                r#"SELECT c."name",c."email",c."phone",c."createdAt",COUNT(o."id"),COALESCE(SUM(o."total"),0)
                  FROM "Customer" c LEFT JOIN "Order" o ON o."customerId"=c."id" AND o."status"<>'CANCELLED'
                  GROUP BY c."id" ORDER BY c."createdAt" DESC"#,
            ).fetch_all(&state.db).await?;
            rows=list.iter().map(|c|json!({"Nama":c.0,"Email":c.1,"Telepon":c.2.as_deref().unwrap_or("-"),
                "Tgl Daftar":c.3,"Jumlah Pesanan":c.4,"Total Belanja":c.5})).collect();
        }
        "profit"=>{
            let pos=sqlx::query_as::<_,(i32,i32)>(
                r#"SELECT t."total",COALESCE(SUM(i."unitCost"*i."quantity"),0)::INTEGER
                  FROM "Transaction" t LEFT JOIN "TransactionItem" i ON i."transactionId"=t."id"
                  WHERE t."createdAt">=$1 AND t."createdAt"<=$2 GROUP BY t."id""#,
            ).bind(from).bind(to).fetch_all(&state.db).await?;
            let online=sqlx::query_as::<_,(i32,i32,i32)>(
                r#"SELECT oi."subtotal",oi."unitCost"*oi."quantity",o."total"
                  FROM "OrderItem" oi JOIN "Order" o ON o."id"=oi."orderId"
                  WHERE o."createdAt">=$1 AND o."createdAt"<=$2 AND o."status"<>'CANCELLED'"#,
            ).bind(from).bind(to).fetch_all(&state.db).await?;
            let revenue:i64=pos.iter().map(|r|i64::from(r.0)).sum::<i64>()+online.iter().map(|r|i64::from(r.0)).sum::<i64>();
            let cogs:i64=pos.iter().map(|r|i64::from(r.1)).sum::<i64>()+online.iter().map(|r|i64::from(r.1)).sum::<i64>();
            let discounts=sqlx::query_scalar::<_,i64>(r#"SELECT COALESCE(SUM("discountAmount"),0) FROM "Transaction" WHERE "createdAt">=$1 AND "createdAt"<=$2"#)
                .bind(from).bind(to).fetch_one(&state.db).await?;
            let net=revenue-discounts;
            rows.push(json!({"Penjualan Kotor":revenue,"Diskon":discounts,"Penjualan Bersih":net,
                "Harga Pokok Penjualan (HPP)":cogs,"Laba Kotor":net-cogs,
                "Margin (%)":if net>0{(net-cogs)*100/net}else{0}}));
        }
        "lowstock"=>{
            let list=sqlx::query_as::<_,(String,Option<String>,Option<String>,String,i32,i32,String)>(
                r#"SELECT p."name",co."name",s."name",v."sku",i."quantity",i."minStock",c."name"
                  FROM "Inventory" i JOIN "ProductVariant" v ON v."id"=i."variantId" JOIN "Product" p ON p."id"=v."productId"
                  JOIN "Category" c ON c."id"=p."categoryId" LEFT JOIN "Color" co ON co."id"=v."colorId"
                  LEFT JOIN "Size" s ON s."id"=v."sizeId" WHERE i."quantity"<=i."minStock" ORDER BY i."quantity""#,
            ).fetch_all(&state.db).await?;
            rows=list.iter().map(|r|json!({"Produk":r.0,"Varian":variant_name(r.1.as_deref(),r.2.as_deref()),
                "SKU":r.3,"Stok":r.4,"Stok Minimum":r.5,"Kategori":r.6,"Status":if r.4==0{"HABIS"}else{"MENIPIS"}})).collect();
        }
        "movements"=>{
            let list=sqlx::query_as::<_,(DateTime<Utc>,String,Option<String>,Option<String>,String,String,i32,i32,i32,Option<String>,Option<String>)>(
                r#"SELECT m."createdAt",p."name",co."name",s."name",v."sku",m."type",m."quantity",m."stockBefore",m."stockAfter",m."reference",u."name"
                  FROM "StockMovement" m JOIN "ProductVariant" v ON v."id"=m."variantId" JOIN "Product" p ON p."id"=v."productId"
                  LEFT JOIN "Color" co ON co."id"=v."colorId" LEFT JOIN "Size" s ON s."id"=v."sizeId" LEFT JOIN "User" u ON u."id"=m."userId"
                  WHERE m."createdAt">=$1 AND m."createdAt"<=$2 ORDER BY m."createdAt" DESC LIMIT 500"#,
            ).bind(from).bind(to).fetch_all(&state.db).await?;
            rows=list.iter().map(|m|json!({"Tanggal":m.0,"Produk":m.1,"Varian":variant_name(m.2.as_deref(),m.3.as_deref()),
                "SKU":m.4,"Tipe":movement_label(&m.5),"Perubahan":m.6,"Stok Awal":m.7,"Stok Akhir":m.8,
                "Referensi":m.9.as_deref().unwrap_or("-"),"Petugas":m.10.as_deref().unwrap_or("-")})).collect();
        }
        "cashier"=>{
            let list=sqlx::query_as::<_,(String,String,i64,i64,i64)>(
                r#"SELECT t."cashierId",t."cashierName",COUNT(*),SUM(t."total"),SUM(t."discountAmount")
                  FROM "Transaction" t WHERE t."createdAt">=$1 AND t."createdAt"<=$2
                  GROUP BY t."cashierId",t."cashierName""#,
            ).bind(from).bind(to).fetch_all(&state.db).await?;
            let item_counts=sqlx::query_as::<_,(String,i64)>(
                r#"SELECT t."cashierId",COALESCE(SUM(i."quantity"),0)
                  FROM "Transaction" t LEFT JOIN "TransactionItem" i ON i."transactionId"=t."id"
                  WHERE t."createdAt">=$1 AND t."createdAt"<=$2 GROUP BY t."cashierId""#,
            ).bind(from).bind(to).fetch_all(&state.db).await?.into_iter().collect::<HashMap<_,_>>();
            let mut grouped=Vec::<(String,i64,i64,i64,i64)>::new();
            for item in list{
                grouped.push((item.1,item.2,item.3,item.4,item_counts.get(&item.0).copied().unwrap_or(0)));
            }
            grouped.sort_by(|a,b|b.2.cmp(&a.2));
            rows=grouped.into_iter().map(|r|json!({"Kasir":r.0,"Jumlah Transaksi":r.1,
                "Total Item":r.4,"Pendapatan":r.2,"Total Diskon":r.3,
                "Rata-rata/Transaksi":if r.1>0{r.2/r.1}else{0}})).collect();
        }
        _=>return Err(ApiError::bad("Tipe laporan tidak valid")),
    }
    if query_param(query,"format")=="csv"{
        return csv_response(kind,&rows);
    }
    Ok(response(json!({"type":kind,"from":from,"to":to,"rows":rows}),StatusCode::OK))
}

fn csv_response(kind:&str,rows:&[Value])->Result<Response,ApiError>{
    let Some(first)=rows.first().and_then(Value::as_object) else{
        let mut response=Response::new(axum::body::Body::from("\u{feff}"));
        response.headers_mut().insert(header::CONTENT_TYPE,HeaderValue::from_static("text/csv; charset=utf-8"));
        response.headers_mut().insert(header::CONTENT_DISPOSITION,HeaderValue::from_static("attachment; filename=\"kikis-laporan.csv\""));
        return Ok(response);
    };
    let keys=first.keys().cloned().collect::<Vec<_>>();
    let escape=|value:&Value|{
        let raw=match value{Value::Null=>String::new(),Value::String(s)=>s.clone(),other=>other.to_string()};
        if raw.chars().any(|character|matches!(character,','|'"'|'\n'|'\r')){
            format!("\"{}\"",raw.replace('"',"\"\""))
        }else{raw}
    };
    let mut content=keys.iter().map(|k|escape(&Value::String(k.clone()))).collect::<Vec<_>>().join(",");
    for row in rows{
        let line=keys.iter().map(|k|escape(row.get(k).unwrap_or(&Value::Null))).collect::<Vec<_>>().join(",");
        content.push('\n');content.push_str(&line);
    }
    let mut response=Response::new(axum::body::Body::from(format!("\u{feff}{content}")));
    response.headers_mut().insert(header::CONTENT_TYPE,HeaderValue::from_static("text/csv; charset=utf-8"));
    let filename=format!("attachment; filename=\"kikis-laporan-{kind}.csv\"");
    response.headers_mut().insert(header::CONTENT_DISPOSITION,HeaderValue::from_str(&filename)
        .map_err(|_|ApiError::new(StatusCode::INTERNAL_SERVER_ERROR,"Gagal membuat respons CSV"))?);
    Ok(response)
}

async fn orders_list(state:&AppState,query:&HashMap<String,String>)->Result<Response,ApiError>{
    let status=query_param(query,"status");
    let search=query_param(query,"search");
    let (page,limit)=pagination(query,20)?;
    let rows=sqlx::query_as::<_,(String,String,Option<String>,String,String,Option<String>,String,String,Option<String>,String,String,Option<String>,i32,i32,i32,i32,Option<String>,DateTime<Utc>)>(
        r#"SELECT o."id",o."orderNumber",o."customerId",o."customerName",o."customerPhone",o."customerEmail",
          o."shippingAddress",o."city",o."province",o."postalCode",o."status",o."voucherCode",
          o."subtotal",o."voucherDiscount",o."shippingCost",o."total",o."note",o."createdAt"
          FROM "Order" o WHERE ($1='' OR o."status"=$1)
            AND ($2='' OR o."orderNumber" ILIKE '%'||$2||'%' OR o."customerName" ILIKE '%'||$2||'%' OR o."customerPhone" ILIKE '%'||$2||'%')
          ORDER BY o."createdAt" DESC LIMIT $3 OFFSET $4"#,
    ).bind(status).bind(search).bind(limit).bind((page-1)*limit).fetch_all(&state.db).await?;
    let total=sqlx::query_scalar::<_,i64>(
        r#"SELECT COUNT(*) FROM "Order" o WHERE ($1='' OR o."status"=$1)
          AND ($2='' OR o."orderNumber" ILIKE '%'||$2||'%' OR o."customerName" ILIKE '%'||$2||'%' OR o."customerPhone" ILIKE '%'||$2||'%')"#,
    ).bind(status).bind(search).fetch_one(&state.db).await?;
    let counts=sqlx::query_as::<_,(String,i64)>(
        r#"SELECT "status",COUNT(*) FROM "Order" GROUP BY "status""#,
    ).fetch_all(&state.db).await?;
    let mut orders=Vec::new();
    for r in rows{
        let items=sqlx::query_as::<_,(String,Option<String>,String,String,i32,i32,i32,i32)>(
            r#"SELECT "id","variantId","productName","variantName","unitPrice","unitCost","quantity","subtotal"
              FROM "OrderItem" WHERE "orderId"=$1"#,
        ).bind(&r.0).fetch_all(&state.db).await?;
        let payments=sqlx::query_as::<_,(String,String,i32,String,Option<String>,Option<DateTime<Utc>>)>(
            r#"SELECT "id","method","amount","status","reference","paidAt" FROM "Payment" WHERE "orderId"=$1"#,
        ).bind(&r.0).fetch_all(&state.db).await?;
        let customer=if let Some(customer_id)=r.2.as_deref(){
            sqlx::query_as::<_,(String,String)>(r#"SELECT "name","email" FROM "Customer" WHERE "id"=$1"#)
                .bind(customer_id).fetch_optional(&state.db).await?
                .map(|c|json!({"name":c.0,"email":c.1}))
        }else{None};
        orders.push(json!({"id":r.0,"orderNumber":r.1,"customerId":r.2,"customerName":r.3,
            "customerPhone":r.4,"customerEmail":r.5,"shippingAddress":r.6,"city":r.7,"province":r.8,
            "postalCode":r.9,"status":r.10,"voucherCode":r.11,"subtotal":r.12,"voucherDiscount":r.13,
            "shippingCost":r.14,"total":r.15,"note":r.16,"createdAt":r.17,"customer":customer,
            "items":items.iter().map(|i|json!({"id":i.0,"variantId":i.1,"productName":i.2,"variantName":i.3,
                "unitPrice":i.4,"unitCost":i.5,"quantity":i.6,"subtotal":i.7})).collect::<Vec<_>>(),
            "payments":payments.iter().map(|p|json!({"id":p.0,"method":p.1,"amount":p.2,"status":p.3,"reference":p.4,"paidAt":p.5})).collect::<Vec<_>>()}));
    }
    let status_counts=counts.into_iter().map(|(key,value)|(key,json!(value))).collect::<serde_json::Map<String,Value>>();
    Ok(response(json!({"orders":orders,"total":total,"page":page,"limit":limit,
        "pages":(total+limit-1)/limit,"statusCounts":status_counts}),StatusCode::OK))
}

async fn orders_update(state:&AppState,user_id:&str,id:&str,body:&Value)->Result<Response,ApiError>{
    let status=text(body,"status").unwrap_or_default();
    if !ORDER_STATUSES.contains(&status){return Err(ApiError::bad("Status tidak valid"));}
    let mut tx=state.db.begin().await?;
    let order=sqlx::query_as::<_,(String,String,i32,String,i32)>(
        r#"SELECT "orderNumber","status","total","paymentMethod","subtotal" FROM "Order" WHERE "id"=$1 FOR UPDATE"#,
    ).bind(id).fetch_optional(&mut *tx).await?
        .ok_or_else(||ApiError::new(StatusCode::NOT_FOUND,"Pesanan tidak ditemukan"))?;
    if order.1=="CANCELLED"{return Err(ApiError::bad("Pesanan sudah dibatalkan"));}
    if order.1=="COMPLETED"{return Err(ApiError::bad("Pesanan sudah selesai"));}
    sqlx::query(r#"UPDATE "Order" SET "status"=$2,"updatedAt"=NOW() WHERE "id"=$1"#)
        .bind(id).bind(status).execute(&mut *tx).await?;
    if ["WAITING_VERIFICATION","PROCESSING","READY_TO_SHIP","SHIPPED","COMPLETED"].contains(&status){
        let updated=sqlx::query(r#"UPDATE "Payment" SET "status"='PAID',"paidAt"=NOW()
            WHERE "orderId"=$1 AND "status"='PENDING'"#).bind(id).execute(&mut *tx).await?;
        if updated.rows_affected()==0{
            let count=sqlx::query_scalar::<_,i64>(r#"SELECT COUNT(*) FROM "Payment" WHERE "orderId"=$1"#)
                .bind(id).fetch_one(&mut *tx).await?;
            if count==0{
                sqlx::query(r#"INSERT INTO "Payment" ("id","orderId","method","amount","status","paidAt")
                  VALUES ($1,$2,$3,$4,'PAID',NOW())"#).bind(new_id()).bind(id).bind(&order.3).bind(order.2)
                    .execute(&mut *tx).await?;
            }
        }
    }
    if status=="CANCELLED"{
        let items=sqlx::query_as::<_,(Option<String>,i32)>(
            r#"SELECT "variantId","quantity" FROM "OrderItem" WHERE "orderId"=$1"#,
        ).bind(id).fetch_all(&mut *tx).await?;
        for (variant_id,quantity) in items{
            if let Some(variant_id)=variant_id{
                update_stock(&mut tx,&variant_id,quantity,"STOCK_ADJUSTMENT",Some(&order.0),
                    Some("Pesanan online dibatalkan, stok dikembalikan"),Some(user_id)).await?;
            }
        }
        sqlx::query(r#"UPDATE "Payment" SET "status"='REFUNDED' WHERE "orderId"=$1 AND "status" IN ('PENDING','PAID')"#)
            .bind(id).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    let updated=sqlx::query_as::<_,(String,String,Option<String>,String,String,Option<String>,String,String,String,Option<String>,String,String,Option<String>,i32,i32,i32,i32,Option<String>,DateTime<Utc>,DateTime<Utc>)>(
        r#"SELECT "id","orderNumber","customerId","customerName","customerPhone","customerEmail",
          "shippingAddress","city","province","postalCode","status","paymentMethod","voucherCode",
          "subtotal","voucherDiscount","shippingCost","total","note","createdAt","updatedAt"
          FROM "Order" WHERE "id"=$1"#,
    ).bind(id).fetch_one(&state.db).await?;
    let items=sqlx::query_as::<_,(String,String,Option<String>,String,String,i32,i32,i32,i32)>(
        r#"SELECT "id","orderId","variantId","productName","variantName","unitPrice","unitCost","quantity","subtotal"
          FROM "OrderItem" WHERE "orderId"=$1"#,
    ).bind(id).fetch_all(&state.db).await?;
    Ok(response(json!({"order":{"id":updated.0,"orderNumber":updated.1,"customerId":updated.2,
        "customerName":updated.3,"customerPhone":updated.4,"customerEmail":updated.5,
        "shippingAddress":updated.6,"city":updated.7,"province":updated.8,"postalCode":updated.9,
        "status":updated.10,"paymentMethod":updated.11,"voucherCode":updated.12,
        "subtotal":updated.13,"voucherDiscount":updated.14,"shippingCost":updated.15,
        "total":updated.16,"note":updated.17,"createdAt":updated.18,"updatedAt":updated.19,
        "items":items.iter().map(|i|json!({"id":i.0,"orderId":i.1,"variantId":i.2,"productName":i.3,
            "variantName":i.4,"unitPrice":i.5,"unitCost":i.6,"quantity":i.7,"subtotal":i.8})).collect::<Vec<_>>()},
        "message":format!("Status pesanan diperbarui menjadi {status}")}),StatusCode::OK))
}

async fn products_list(state:&AppState,query:&HashMap<String,String>)->Result<Response,ApiError>{
    let search=query_param(query,"search");
    let category=query_param(query,"category");
    let (page,limit)=pagination(query,20)?;
    let rows=sqlx::query_as::<_,(String,String,String,Option<String>,String,String,i32,i32,bool,bool,Option<String>,DateTime<Utc>)>(
        r#"SELECT p."id",p."name",p."slug",p."description",p."categoryId",c."name",
          p."basePrice",p."costPrice",p."isActive",p."isFeatured",
          (SELECT pi."url" FROM "ProductImage" pi WHERE pi."productId"=p."id" ORDER BY pi."sortOrder" LIMIT 1),p."createdAt"
          FROM "Product" p JOIN "Category" c ON c."id"=p."categoryId"
          WHERE ($1='' OR p."name" ILIKE '%'||$1||'%' OR p."slug" ILIKE '%'||$1||'%')
            AND ($2='' OR p."categoryId"=$2)
          ORDER BY p."createdAt" DESC LIMIT $3 OFFSET $4"#,
    ).bind(search).bind(category).bind(limit).bind((page-1)*limit).fetch_all(&state.db).await?;
    let total=sqlx::query_scalar::<_,i64>(
        r#"SELECT COUNT(*) FROM "Product" p WHERE ($1='' OR p."name" ILIKE '%'||$1||'%' OR p."slug" ILIKE '%'||$1||'%')
          AND ($2='' OR p."categoryId"=$2)"#,
    ).bind(search).bind(category).fetch_one(&state.db).await?;
    let mut products=Vec::with_capacity(rows.len());
    for r in rows{
        let variants=sqlx::query_as::<_,(String,String,String,String,i32,i32,i32,i32,bool,Option<String>,Option<String>)>(
            r#"SELECT v."id",v."sku",v."barcode",COALESCE(s."name",''),v."price",v."costPrice",
              COALESCE(i."quantity",0),COALESCE(i."minStock",5),v."isActive",c."name",c."hexCode"
              FROM "ProductVariant" v LEFT JOIN "Size" s ON s."id"=v."sizeId"
              LEFT JOIN "Color" c ON c."id"=v."colorId" LEFT JOIN "Inventory" i ON i."variantId"=v."id"
              WHERE v."productId"=$1 ORDER BY v."createdAt""#,
        ).bind(&r.0).fetch_all(&state.db).await?;
        products.push(json!({"id":r.0,"name":r.1,"slug":r.2,"description":r.3,
            "categoryId":r.4,"categoryName":r.5,"basePrice":r.6,"costPrice":r.7,
            "isActive":r.8,"isFeatured":r.9,"image":r.10,"createdAt":r.11,
            "variants":variants.iter().map(|v|json!({"id":v.0,"sku":v.1,"barcode":v.2,
                "size":if v.3.is_empty(){None::<String>}else{Some(v.3.clone())},"price":v.4,
                "costPrice":v.5,"stock":v.6,"minStock":v.7,"isActive":v.8,
                "color":v.9,"colorHex":v.10})).collect::<Vec<_>>()}));
    }
    Ok(response(json!({"products":products,"total":total,"page":page,"limit":limit,
        "pages":(total+limit-1)/limit}),StatusCode::OK))
}

async fn unique_product_slug(state:&AppState,name:&str)->Result<String,ApiError>{
    let base=slugify(name);
    if base.is_empty(){return Err(ApiError::bad("Nama produk tidak valid"));}
    let mut slug=base.clone();
    let mut suffix=2;
    loop{
        let exists=sqlx::query_scalar::<_,bool>(r#"SELECT EXISTS(SELECT 1 FROM "Product" WHERE "slug"=$1)"#)
            .bind(&slug).fetch_one(&state.db).await?;
        if !exists{return Ok(slug);}
        slug=format!("{base}-{suffix}");
        suffix+=1;
    }
}

async fn generated_sku(tx:&mut Transaction<'_,Postgres>,slug:&str)->Result<String,ApiError>{
    let prefix=slug.to_uppercase().chars().filter(|c|c.is_ascii_alphanumeric()||*c=='-').take(12).collect::<String>();
    for _ in 0..50{
        let suffix=Uuid::new_v4().as_u128()%9000+1000;
        let sku=format!("KIK-{}-{suffix}",if prefix.is_empty(){"PROD"}else{&prefix});
        let exists=sqlx::query_scalar::<_,bool>(r#"SELECT EXISTS(SELECT 1 FROM "ProductVariant" WHERE "sku"=$1)"#)
            .bind(&sku).fetch_one(&mut **tx).await?;
        if !exists{return Ok(sku);}
    }
    Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR,"Gagal membuat SKU unik, coba lagi"))
}

async fn generated_barcode(tx:&mut Transaction<'_,Postgres>)->Result<String,ApiError>{
    for _ in 0..50{
        let code=format!("899{}",Uuid::new_v4().as_u128()%9_000_000_000+1_000_000_000);
        let exists=sqlx::query_scalar::<_,bool>(r#"SELECT EXISTS(SELECT 1 FROM "ProductVariant" WHERE "barcode"=$1)"#)
            .bind(&code).fetch_one(&mut **tx).await?;
        if !exists{return Ok(code);}
    }
    Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR,"Gagal membuat barcode unik, coba lagi"))
}

async fn products_create(state:&AppState,body:&Value)->Result<Response,ApiError>{
    let name=text(body,"name").unwrap_or_default().trim();
    let category_id=text(body,"categoryId").unwrap_or_default();
    if name.is_empty(){return Err(ApiError::bad("Nama produk wajib diisi"));}
    if category_id.is_empty(){return Err(ApiError::bad("Kategori wajib dipilih"));}
    let variants=body.get("variants").and_then(Value::as_array).ok_or_else(||ApiError::bad("Minimal satu varian wajib ditambahkan"))?;
    if variants.is_empty(){return Err(ApiError::bad("Minimal satu varian wajib ditambahkan"));}
    let mut variant_data=Vec::with_capacity(variants.len());
    for variant in variants{
        let price=parse_int(variant.get("price"),0)?;
        if price<=0{return Err(ApiError::bad("Harga jual varian wajib lebih dari 0"));}
        let cost=parse_int(variant.get("costPrice"),parse_int(body.get("costPrice"),0)?)?;
        let stock=parse_int(variant.get("stock"),0)?;
        if cost<0||stock<0{return Err(ApiError::bad("Modal dan stok tidak boleh negatif"));}
        variant_data.push((variant,price,cost,stock));
    }
    let category=sqlx::query_scalar::<_,String>(r#"SELECT "id" FROM "Category" WHERE "id"=$1"#)
        .bind(category_id).fetch_optional(&state.db).await?
        .ok_or_else(||ApiError::bad("Kategori tidak ditemukan"))?;
    let slug=unique_product_slug(state,name).await?;
    let base_price=parse_int(body.get("basePrice"),variant_data[0].1)?;
    let cost_price=parse_int(body.get("costPrice"),0)?;
    let description=text(body,"description").map(str::trim).filter(|v|!v.is_empty());
    let featured=body.get("isFeatured").and_then(Value::as_bool).unwrap_or(false);
    let product_id=new_id();
    let mut tx=state.db.begin().await?;
    sqlx::query(r#"INSERT INTO "Product" ("id","name","slug","description","categoryId","basePrice","costPrice","isFeatured")
        VALUES ($1,$2,$3,$4,$5,$6,$7,$8)"#)
        .bind(&product_id).bind(name).bind(&slug).bind(description).bind(category).bind(base_price).bind(cost_price).bind(featured)
        .execute(&mut *tx).await.map_err(db_error)?;
    if let Some(images)=body.get("images").and_then(Value::as_array){
        for (index,image) in images.iter().filter(|image|text(image,"url").is_some_and(|url|!url.trim().is_empty())).enumerate(){
            sqlx::query(r#"INSERT INTO "ProductImage" ("id","productId","url","altText","sortOrder","isPrimary")
                VALUES ($1,$2,$3,$4,$5,$6)"#).bind(new_id()).bind(&product_id)
                .bind(text(image,"url").unwrap_or_default().trim())
                .bind(text(image,"altText").unwrap_or(name)).bind(index as i32).bind(index==0)
                .execute(&mut *tx).await?;
        }
    }
    for (variant,price,cost,stock) in variant_data{
        let sku=match text(variant,"sku").map(str::trim).filter(|s|!s.is_empty()){
            Some(sku)=>sku.to_owned(),None=>generated_sku(&mut tx,&slug).await?,
        };
        let barcode=match text(variant,"barcode").map(str::trim).filter(|s|!s.is_empty()){
            Some(code)=>code.to_owned(),None=>generated_barcode(&mut tx).await?,
        };
        let size_id=text(variant,"sizeId").filter(|s|!s.is_empty());
        let color_id=text(variant,"colorId").filter(|s|!s.is_empty());
        let variant_id=new_id();
        sqlx::query(r#"INSERT INTO "ProductVariant" ("id","productId","sizeId","colorId","sku","barcode","price","costPrice")
          VALUES ($1,$2,$3,$4,$5,$6,$7,$8)"#).bind(&variant_id).bind(&product_id).bind(size_id).bind(color_id)
            .bind(sku).bind(barcode).bind(price).bind(cost).execute(&mut *tx).await.map_err(db_error)?;
        sqlx::query(r#"INSERT INTO "Inventory" ("id","variantId","quantity","minStock") VALUES ($1,$2,$3,5)"#)
            .bind(new_id()).bind(variant_id).bind(stock).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(response(json!({"product":{"id":product_id,"name":name,"slug":slug,"categoryId":category_id,
        "basePrice":base_price,"costPrice":cost_price,"isFeatured":featured},
        "message":"Produk berhasil dibuat"}),StatusCode::CREATED))
}

async fn product_get(state:&AppState,id:&str)->Result<Response,ApiError>{
    let product=sqlx::query_as::<_,(String,String,String,Option<String>,String,i32,i32,bool,bool,DateTime<Utc>,DateTime<Utc>,String,String)>(
        r#"SELECT p."id",p."name",p."slug",p."description",p."categoryId",p."basePrice",p."costPrice",
          p."isActive",p."isFeatured",p."createdAt",p."updatedAt",c."id",c."name"
          FROM "Product" p JOIN "Category" c ON c."id"=p."categoryId" WHERE p."id"=$1"#,
    ).bind(id).fetch_optional(&state.db).await?
        .ok_or_else(||ApiError::new(StatusCode::NOT_FOUND,"Produk tidak ditemukan"))?;
    let images=sqlx::query_as::<_,(String,String,Option<String>,i32,bool)>(
        r#"SELECT "id","url","altText","sortOrder","isPrimary" FROM "ProductImage" WHERE "productId"=$1 ORDER BY "sortOrder""#,
    ).bind(id).fetch_all(&state.db).await?;
    let variants=sqlx::query_as::<_,(String,String,Option<String>,Option<String>,String,String,i32,i32,bool,DateTime<Utc>,DateTime<Utc>)>(
        r#"SELECT v."id",v."productId",v."sizeId",v."colorId",v."sku",v."barcode",v."price",v."costPrice",
          v."isActive",v."createdAt",v."updatedAt"
          FROM "ProductVariant" v
          WHERE v."productId"=$1 ORDER BY v."createdAt""#,
    ).bind(id).fetch_all(&state.db).await?;
    let mut variant_values=Vec::new();
    for v in variants{
        let size=if let Some(size_id)=v.2.as_deref(){sqlx::query_as::<_,(String,String,i32)>(
            r#"SELECT "id","name","sortOrder" FROM "Size" WHERE "id"=$1"#).bind(size_id).fetch_optional(&state.db).await?}else{None};
        let color=if let Some(color_id)=v.3.as_deref(){sqlx::query_as::<_,(String,String,String)>(
            r#"SELECT "id","name","hexCode" FROM "Color" WHERE "id"=$1"#).bind(color_id).fetch_optional(&state.db).await?}else{None};
        let inventory=sqlx::query_as::<_,(String,String,i32,i32,DateTime<Utc>)>(
            r#"SELECT "id","variantId","quantity","minStock","updatedAt" FROM "Inventory" WHERE "variantId"=$1"#,
        ).bind(&v.0).fetch_optional(&state.db).await?;
        variant_values.push(json!({"id":v.0,"productId":v.1,"sizeId":v.2,"colorId":v.3,"sku":v.4,"barcode":v.5,
            "price":v.6,"costPrice":v.7,"isActive":v.8,"createdAt":v.9,"updatedAt":v.10,
            "size":size.map(|s|json!({"id":s.0,"name":s.1,"sortOrder":s.2})),
            "color":color.map(|c|json!({"id":c.0,"name":c.1,"hexCode":c.2})),
            "inventory":inventory.map(|i|json!({"id":i.0,"variantId":i.1,"quantity":i.2,"minStock":i.3,"updatedAt":i.4}))}));
    }
    Ok(response(json!({"product":{"id":product.0,"name":product.1,"slug":product.2,"description":product.3,
        "categoryId":product.4,"basePrice":product.5,"costPrice":product.6,"isActive":product.7,"isFeatured":product.8,
        "createdAt":product.9,"updatedAt":product.10,"category":{"id":product.11,"name":product.12},
        "images":images.iter().map(|i|json!({"id":i.0,"url":i.1,"altText":i.2,"sortOrder":i.3,"isPrimary":i.4})).collect::<Vec<_>>(),
        "variants":variant_values}}),StatusCode::OK))
}

async fn product_update(state:&AppState,id:&str,body:&Value)->Result<Response,ApiError>{
    let old=sqlx::query_as::<_,(String,Option<String>,String,i32,i32,bool,bool)>(
        r#"SELECT "name","description","categoryId","basePrice","costPrice","isActive","isFeatured" FROM "Product" WHERE "id"=$1"#,
    ).bind(id).fetch_optional(&state.db).await?
        .ok_or_else(||ApiError::new(StatusCode::NOT_FOUND,"Produk tidak ditemukan"))?;
    let name=text(body,"name").filter(|s|!s.trim().is_empty()).unwrap_or(&old.0);
    let description=if body.get("description").is_some(){text(body,"description").map(str::to_owned)}else{old.1};
    let category=text(body,"categoryId").unwrap_or(&old.2);
    if category!=old.2{
        let exists=sqlx::query_scalar::<_,bool>(r#"SELECT EXISTS(SELECT 1 FROM "Category" WHERE "id"=$1)"#)
            .bind(category).fetch_one(&state.db).await?;
        if !exists{return Err(ApiError::bad("Kategori tidak ditemukan"));}
    }
    let base=parse_int(body.get("basePrice"),old.3)?;
    let cost=parse_int(body.get("costPrice"),old.4)?;
    let active=body.get("isActive").and_then(Value::as_bool).unwrap_or(old.5);
    let featured=body.get("isFeatured").and_then(Value::as_bool).unwrap_or(old.6);
    let mut tx=state.db.begin().await?;
    sqlx::query(r#"UPDATE "Product" SET "name"=$2,"description"=$3,"categoryId"=$4,"basePrice"=$5,
        "costPrice"=$6,"isActive"=$7,"isFeatured"=$8,"updatedAt"=NOW() WHERE "id"=$1"#)
        .bind(id).bind(name).bind(description).bind(category).bind(base).bind(cost).bind(active).bind(featured)
        .execute(&mut *tx).await?;
    if let Some(images_value)=body.get("images"){
        sqlx::query(r#"DELETE FROM "ProductImage" WHERE "productId"=$1"#).bind(id).execute(&mut *tx).await?;
        let images=images_value.as_array().cloned().unwrap_or_default();
        for (index,image) in images.iter().filter(|image|text(image,"url").is_some_and(|url|!url.trim().is_empty())).enumerate(){
            sqlx::query(r#"INSERT INTO "ProductImage" ("id","productId","url","altText","sortOrder","isPrimary")
                VALUES ($1,$2,$3,$4,$5,$6)"#).bind(new_id()).bind(id)
                .bind(text(image,"url").unwrap_or_default().trim())
                .bind(text(image,"altText").unwrap_or(name)).bind(index as i32).bind(index==0)
                .execute(&mut *tx).await?;
        }
    }
    tx.commit().await?;
    Ok(response(json!({"message":"Produk berhasil diperbarui"}),StatusCode::OK))
}

async fn product_delete(state:&AppState,id:&str)->Result<Response,ApiError>{
    let exists=sqlx::query_scalar::<_,bool>(r#"SELECT EXISTS(SELECT 1 FROM "Product" WHERE "id"=$1)"#)
        .bind(id).fetch_one(&state.db).await?;
    if !exists{return Err(ApiError::new(StatusCode::NOT_FOUND,"Produk tidak ditemukan"));}
    let used=sqlx::query_scalar::<_,bool>(
        r#"SELECT EXISTS(SELECT 1 FROM "OrderItem" oi JOIN "ProductVariant" v ON v."id"=oi."variantId" WHERE v."productId"=$1)
          OR EXISTS(SELECT 1 FROM "TransactionItem" ti JOIN "ProductVariant" v ON v."id"=ti."variantId" WHERE v."productId"=$1)"#,
    ).bind(id).fetch_one(&state.db).await?;
    if used{
        sqlx::query(r#"UPDATE "Product" SET "isActive"=FALSE,"updatedAt"=NOW() WHERE "id"=$1"#)
            .bind(id).execute(&state.db).await?;
        return Ok(response(json!({"message":"Produk memiliki riwayat transaksi, dinonaktifkan (soft delete)"}),StatusCode::OK));
    }
    sqlx::query(r#"DELETE FROM "Product" WHERE "id"=$1"#).bind(id).execute(&state.db).await.map_err(db_error)?;
    Ok(response(json!({"message":"Produk berhasil dihapus"}),StatusCode::OK))
}

async fn variant_update(state:&AppState,id:&str,body:&Value)->Result<Response,ApiError>{
    let exists=sqlx::query_scalar::<_,bool>(r#"SELECT EXISTS(SELECT 1 FROM "ProductVariant" WHERE "id"=$1)"#)
        .bind(id).fetch_one(&state.db).await?;
    if !exists{return Err(ApiError::new(StatusCode::NOT_FOUND,"Varian tidak ditemukan"));}
    let price=if body.get("price").is_some(){parse_int(body.get("price"),0)?}else{
        sqlx::query_scalar::<_,i32>(r#"SELECT "price" FROM "ProductVariant" WHERE "id"=$1"#).bind(id).fetch_one(&state.db).await?
    };
    if price<=0{return Err(ApiError::bad("Harga jual wajib lebih dari 0"));}
    let cost=if body.get("costPrice").is_some(){parse_int(body.get("costPrice"),0)?}else{
        sqlx::query_scalar::<_,i32>(r#"SELECT "costPrice" FROM "ProductVariant" WHERE "id"=$1"#).bind(id).fetch_one(&state.db).await?
    };
    if cost<0{return Err(ApiError::bad("Modal tidak boleh negatif"));}
    let active=body.get("isActive").and_then(Value::as_bool);
    let sku=text(body,"sku").map(str::trim).filter(|s|!s.is_empty());
    if let Some(sku)=sku{
        let duplicate=sqlx::query_scalar::<_,bool>(r#"SELECT EXISTS(SELECT 1 FROM "ProductVariant" WHERE "sku"=$1 AND "id"<>$2)"#)
            .bind(sku).bind(id).fetch_one(&state.db).await?;
        if duplicate{return Err(ApiError::new(StatusCode::CONFLICT,"SKU sudah digunakan varian lain"));}
    }
    let row=sqlx::query_as::<_,(String,String,Option<String>,Option<String>,String,i32,String,i32,bool,DateTime<Utc>,DateTime<Utc>)>(
        r#"UPDATE "ProductVariant" SET "price"=$2,"costPrice"=$3,
          "isActive"=COALESCE($4,"isActive"),"sku"=COALESCE($5,"sku"),"updatedAt"=NOW()
          WHERE "id"=$1 RETURNING "id","productId","sizeId","colorId","sku","price","barcode","costPrice",
            "isActive","createdAt","updatedAt""#,
    ).bind(id).bind(price).bind(cost).bind(active).bind(sku).fetch_optional(&state.db).await.map_err(db_error)?
        .ok_or_else(||ApiError::new(StatusCode::NOT_FOUND,"Varian tidak ditemukan"))?;
    let product_name=sqlx::query_scalar::<_,String>(r#"SELECT "name" FROM "Product" WHERE "id"=$1"#)
        .bind(&row.1).fetch_one(&state.db).await?;
    let size=if let Some(size_id)=row.2.as_deref(){sqlx::query_scalar::<_,String>(r#"SELECT "name" FROM "Size" WHERE "id"=$1"#)
        .bind(size_id).fetch_optional(&state.db).await?}else{None};
    let color=if let Some(color_id)=row.3.as_deref(){sqlx::query_as::<_,(String,String)>(r#"SELECT "name","hexCode" FROM "Color" WHERE "id"=$1"#)
        .bind(color_id).fetch_optional(&state.db).await?}else{None};
    let inventory=sqlx::query_as::<_,(i32,i32)>(r#"SELECT "quantity","minStock" FROM "Inventory" WHERE "variantId"=$1"#)
        .bind(id).fetch_optional(&state.db).await?;
    Ok(response(json!({"variant":{"id":row.0,"productId":row.1,"sizeId":row.2,"colorId":row.3,
        "sku":row.4,"price":row.5,"barcode":row.6,"costPrice":row.7,"isActive":row.8,
        "createdAt":row.9,"updatedAt":row.10,"product":{"name":product_name},
        "size":size.map(|name|json!({"name":name})),
        "color":color.map(|c|json!({"name":c.0,"hexCode":c.1})),
        "inventory":inventory.map(|i|json!({"quantity":i.0,"minStock":i.1}))},
        "message":"Varian berhasil diperbarui"}),StatusCode::OK))
}

async fn variant_delete(state:&AppState,id:&str)->Result<Response,ApiError>{
    let used=sqlx::query_scalar::<_,bool>(
        r#"SELECT EXISTS(SELECT 1 FROM "OrderItem" WHERE "variantId"=$1)
          OR EXISTS(SELECT 1 FROM "TransactionItem" WHERE "variantId"=$1)"#,
    ).bind(id).fetch_one(&state.db).await?;
    if used{
        let result=sqlx::query(r#"UPDATE "ProductVariant" SET "isActive"=FALSE,"updatedAt"=NOW() WHERE "id"=$1"#)
            .bind(id).execute(&state.db).await?;
        if result.rows_affected()==0{return Err(ApiError::new(StatusCode::NOT_FOUND,"Varian tidak ditemukan"));}
        return Ok(response(json!({"message":"Varian memiliki riwayat transaksi, dinonaktifkan"}),StatusCode::OK));
    }
    let result=sqlx::query(r#"DELETE FROM "ProductVariant" WHERE "id"=$1"#).bind(id).execute(&state.db).await.map_err(db_error)?;
    if result.rows_affected()==0{return Err(ApiError::new(StatusCode::NOT_FOUND,"Varian tidak ditemukan"));}
    Ok(response(json!({"message":"Varian berhasil dihapus"}),StatusCode::OK))
}
