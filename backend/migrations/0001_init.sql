CREATE TABLE IF NOT EXISTS "User" (
  "id" TEXT PRIMARY KEY, "name" TEXT NOT NULL, "email" TEXT NOT NULL UNIQUE,
  "passwordHash" TEXT NOT NULL, "role" TEXT NOT NULL DEFAULT 'CASHIER',
  "isActive" BOOLEAN NOT NULL DEFAULT TRUE, "createdAt" TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  "updatedAt" TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE TABLE IF NOT EXISTS "Customer" (
  "id" TEXT PRIMARY KEY, "name" TEXT NOT NULL, "email" TEXT NOT NULL UNIQUE,
  "phone" TEXT, "passwordHash" TEXT NOT NULL, "isActive" BOOLEAN NOT NULL DEFAULT TRUE,
  "createdAt" TIMESTAMPTZ NOT NULL DEFAULT NOW(), "updatedAt" TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE TABLE IF NOT EXISTS "Address" (
  "id" TEXT PRIMARY KEY, "customerId" TEXT NOT NULL REFERENCES "Customer"("id") ON DELETE CASCADE,
  "label" TEXT NOT NULL DEFAULT 'Rumah', "street" TEXT NOT NULL, "city" TEXT NOT NULL,
  "province" TEXT NOT NULL, "postalCode" TEXT NOT NULL, "isDefault" BOOLEAN NOT NULL DEFAULT FALSE,
  "createdAt" TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE TABLE IF NOT EXISTS "Category" (
  "id" TEXT PRIMARY KEY, "name" TEXT NOT NULL UNIQUE, "slug" TEXT NOT NULL UNIQUE,
  "description" TEXT, "isActive" BOOLEAN NOT NULL DEFAULT TRUE, "sortOrder" INTEGER NOT NULL DEFAULT 0,
  "createdAt" TIMESTAMPTZ NOT NULL DEFAULT NOW(), "updatedAt" TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE TABLE IF NOT EXISTS "Product" (
  "id" TEXT PRIMARY KEY, "name" TEXT NOT NULL, "slug" TEXT NOT NULL UNIQUE, "description" TEXT,
  "categoryId" TEXT NOT NULL REFERENCES "Category"("id"), "basePrice" INTEGER NOT NULL DEFAULT 0,
  "costPrice" INTEGER NOT NULL DEFAULT 0, "isActive" BOOLEAN NOT NULL DEFAULT TRUE,
  "isFeatured" BOOLEAN NOT NULL DEFAULT FALSE, "createdAt" TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  "updatedAt" TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE TABLE IF NOT EXISTS "ProductImage" (
  "id" TEXT PRIMARY KEY, "productId" TEXT NOT NULL REFERENCES "Product"("id") ON DELETE CASCADE,
  "url" TEXT NOT NULL, "altText" TEXT, "sortOrder" INTEGER NOT NULL DEFAULT 0,
  "isPrimary" BOOLEAN NOT NULL DEFAULT FALSE
);
CREATE TABLE IF NOT EXISTS "Size" (
  "id" TEXT PRIMARY KEY, "name" TEXT NOT NULL UNIQUE, "sortOrder" INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS "Color" (
  "id" TEXT PRIMARY KEY, "name" TEXT NOT NULL UNIQUE, "hexCode" TEXT NOT NULL DEFAULT '#CCCCCC'
);
CREATE TABLE IF NOT EXISTS "ProductVariant" (
  "id" TEXT PRIMARY KEY, "productId" TEXT NOT NULL REFERENCES "Product"("id") ON DELETE CASCADE,
  "sizeId" TEXT REFERENCES "Size"("id"), "colorId" TEXT REFERENCES "Color"("id"),
  "sku" TEXT NOT NULL UNIQUE, "barcode" TEXT NOT NULL UNIQUE, "price" INTEGER NOT NULL,
  "costPrice" INTEGER NOT NULL, "isActive" BOOLEAN NOT NULL DEFAULT TRUE,
  "createdAt" TIMESTAMPTZ NOT NULL DEFAULT NOW(), "updatedAt" TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE TABLE IF NOT EXISTS "Inventory" (
  "id" TEXT PRIMARY KEY, "variantId" TEXT NOT NULL UNIQUE REFERENCES "ProductVariant"("id") ON DELETE CASCADE,
  "quantity" INTEGER NOT NULL DEFAULT 0, "minStock" INTEGER NOT NULL DEFAULT 5,
  "updatedAt" TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE TABLE IF NOT EXISTS "StockMovement" (
  "id" TEXT PRIMARY KEY, "variantId" TEXT NOT NULL REFERENCES "ProductVariant"("id"),
  "type" TEXT NOT NULL, "quantity" INTEGER NOT NULL, "stockBefore" INTEGER NOT NULL,
  "stockAfter" INTEGER NOT NULL, "reference" TEXT, "note" TEXT,
  "userId" TEXT REFERENCES "User"("id"), "createdAt" TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE TABLE IF NOT EXISTS "Supplier" (
  "id" TEXT PRIMARY KEY, "name" TEXT NOT NULL, "phone" TEXT, "email" TEXT, "address" TEXT,
  "createdAt" TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE TABLE IF NOT EXISTS "Purchase" (
  "id" TEXT PRIMARY KEY, "supplierId" TEXT NOT NULL REFERENCES "Supplier"("id"),
  "invoiceNo" TEXT NOT NULL UNIQUE, "total" INTEGER NOT NULL DEFAULT 0, "note" TEXT,
  "createdAt" TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE TABLE IF NOT EXISTS "PurchaseItem" (
  "id" TEXT PRIMARY KEY, "purchaseId" TEXT NOT NULL REFERENCES "Purchase"("id") ON DELETE CASCADE,
  "variantId" TEXT NOT NULL REFERENCES "ProductVariant"("id"), "quantity" INTEGER NOT NULL,
  "unitCost" INTEGER NOT NULL, "subtotal" INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS "Order" (
  "id" TEXT PRIMARY KEY, "orderNumber" TEXT NOT NULL UNIQUE, "customerId" TEXT REFERENCES "Customer"("id"),
  "customerName" TEXT NOT NULL, "customerPhone" TEXT NOT NULL, "customerEmail" TEXT,
  "shippingAddress" TEXT NOT NULL, "city" TEXT NOT NULL, "province" TEXT NOT NULL, "postalCode" TEXT,
  "status" TEXT NOT NULL DEFAULT 'PENDING_PAYMENT', "paymentMethod" TEXT NOT NULL DEFAULT 'TRANSFER',
  "voucherCode" TEXT, "subtotal" INTEGER NOT NULL, "voucherDiscount" INTEGER NOT NULL DEFAULT 0,
  "shippingCost" INTEGER NOT NULL DEFAULT 0, "total" INTEGER NOT NULL, "note" TEXT,
  "createdAt" TIMESTAMPTZ NOT NULL DEFAULT NOW(), "updatedAt" TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE TABLE IF NOT EXISTS "OrderItem" (
  "id" TEXT PRIMARY KEY, "orderId" TEXT NOT NULL REFERENCES "Order"("id") ON DELETE CASCADE,
  "variantId" TEXT REFERENCES "ProductVariant"("id"), "productName" TEXT NOT NULL,
  "variantName" TEXT NOT NULL, "sku" TEXT NOT NULL, "unitPrice" INTEGER NOT NULL,
  "unitCost" INTEGER NOT NULL, "quantity" INTEGER NOT NULL, "subtotal" INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS "Payment" (
  "id" TEXT PRIMARY KEY, "orderId" TEXT REFERENCES "Order"("id"), "transactionId" TEXT,
  "method" TEXT NOT NULL, "amount" INTEGER NOT NULL, "status" TEXT NOT NULL DEFAULT 'PENDING',
  "reference" TEXT, "paidAt" TIMESTAMPTZ, "createdAt" TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE TABLE IF NOT EXISTS "CashierShift" (
  "id" TEXT PRIMARY KEY, "cashierId" TEXT NOT NULL REFERENCES "User"("id"),
  "openingCash" INTEGER NOT NULL DEFAULT 0, "closingCash" INTEGER,
  "status" TEXT NOT NULL DEFAULT 'OPEN', "openedAt" TIMESTAMPTZ NOT NULL DEFAULT NOW(), "closedAt" TIMESTAMPTZ
);
CREATE TABLE IF NOT EXISTS "Transaction" (
  "id" TEXT PRIMARY KEY, "transactionNumber" TEXT NOT NULL UNIQUE, "cashierId" TEXT NOT NULL REFERENCES "User"("id"),
  "cashierName" TEXT NOT NULL, "shiftId" TEXT REFERENCES "CashierShift"("id"),
  "subtotal" INTEGER NOT NULL, "discountType" TEXT NOT NULL DEFAULT 'NONE',
  "discountValue" INTEGER NOT NULL DEFAULT 0, "discountAmount" INTEGER NOT NULL DEFAULT 0,
  "total" INTEGER NOT NULL, "paidAmount" INTEGER NOT NULL, "changeAmount" INTEGER NOT NULL,
  "paymentMethod" TEXT NOT NULL DEFAULT 'CASH', "customerName" TEXT, "note" TEXT,
  "createdAt" TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE TABLE IF NOT EXISTS "TransactionItem" (
  "id" TEXT PRIMARY KEY, "transactionId" TEXT NOT NULL REFERENCES "Transaction"("id") ON DELETE CASCADE,
  "variantId" TEXT NOT NULL REFERENCES "ProductVariant"("id"), "productName" TEXT NOT NULL,
  "variantName" TEXT NOT NULL, "sku" TEXT NOT NULL, "barcode" TEXT NOT NULL,
  "unitPrice" INTEGER NOT NULL, "unitCost" INTEGER NOT NULL, "quantity" INTEGER NOT NULL,
  "subtotal" INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS "Discount" (
  "id" TEXT PRIMARY KEY, "name" TEXT NOT NULL, "type" TEXT NOT NULL DEFAULT 'PERCENT',
  "value" INTEGER NOT NULL, "productId" TEXT REFERENCES "Product"("id"),
  "startDate" TIMESTAMPTZ, "endDate" TIMESTAMPTZ, "isActive" BOOLEAN NOT NULL DEFAULT TRUE,
  "createdAt" TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE TABLE IF NOT EXISTS "Voucher" (
  "id" TEXT PRIMARY KEY, "code" TEXT NOT NULL UNIQUE, "name" TEXT NOT NULL,
  "type" TEXT NOT NULL DEFAULT 'FIXED', "value" INTEGER NOT NULL, "minPurchase" INTEGER NOT NULL DEFAULT 0,
  "maxDiscount" INTEGER, "quota" INTEGER NOT NULL DEFAULT 100, "usedCount" INTEGER NOT NULL DEFAULT 0,
  "startDate" TIMESTAMPTZ, "endDate" TIMESTAMPTZ, "isActive" BOOLEAN NOT NULL DEFAULT TRUE,
  "createdAt" TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE TABLE IF NOT EXISTS "StoreSetting" (
  "id" TEXT PRIMARY KEY DEFAULT 'main', "storeName" TEXT NOT NULL DEFAULT 'KIKIS',
  "tagline" TEXT NOT NULL DEFAULT 'Style Made Simple.', "address" TEXT NOT NULL DEFAULT '',
  "phone" TEXT NOT NULL DEFAULT '', "email" TEXT NOT NULL DEFAULT '',
  "receiptFooter" TEXT NOT NULL DEFAULT 'Terima kasih telah berbelanja di KIKIS',
  "logoUrl" TEXT, "createdAt" TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  "updatedAt" TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE TABLE IF NOT EXISTS "AuditLog" (
  "id" TEXT PRIMARY KEY, "userId" TEXT REFERENCES "User"("id"), "userName" TEXT,
  "action" TEXT NOT NULL, "entity" TEXT NOT NULL, "entityId" TEXT, "data" TEXT,
  "createdAt" TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX IF NOT EXISTS "Product_categoryId_idx" ON "Product"("categoryId");
CREATE INDEX IF NOT EXISTS "Product_isActive_idx" ON "Product"("isActive");
CREATE INDEX IF NOT EXISTS "ProductVariant_productId_idx" ON "ProductVariant"("productId");
CREATE INDEX IF NOT EXISTS "StockMovement_variantId_idx" ON "StockMovement"("variantId");
CREATE INDEX IF NOT EXISTS "StockMovement_createdAt_idx" ON "StockMovement"("createdAt");
CREATE INDEX IF NOT EXISTS "Order_status_idx" ON "Order"("status");
CREATE INDEX IF NOT EXISTS "Order_customerId_idx" ON "Order"("customerId");
CREATE INDEX IF NOT EXISTS "Transaction_cashierId_idx" ON "Transaction"("cashierId");
