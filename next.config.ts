import type { NextConfig } from "next";

const nextConfig: NextConfig = {
  reactStrictMode: false,
  // Vercel handles output automatically — do NOT set output:"standalone"
  images: {
    remotePatterns: [
      { protocol: "https", hostname: "**" },
    ],
  },
  async rewrites() {
    const rustApiUrl = process.env.RUST_API_URL?.replace(/\/+$/, '')
    if (!rustApiUrl) return []

    return {
      beforeFiles: [
        { source: '/api/admin/:path*', destination: `${rustApiUrl}/api/admin/:path*` },
        { source: '/api/auth/:path*', destination: `${rustApiUrl}/api/auth/:path*` },
        { source: '/api/categories', destination: `${rustApiUrl}/api/categories` },
        { source: '/api/products', destination: `${rustApiUrl}/api/products` },
        { source: '/api/products/:slug', destination: `${rustApiUrl}/api/products/:slug` },
        { source: '/api/cart/validate', destination: `${rustApiUrl}/api/cart/validate` },
        { source: '/api/vouchers/validate', destination: `${rustApiUrl}/api/vouchers/validate` },
        { source: '/api/orders', destination: `${rustApiUrl}/api/orders` },
        { source: '/api/orders/:number', destination: `${rustApiUrl}/api/orders/:number` },
        { source: '/api/pos/:path*', destination: `${rustApiUrl}/api/pos/:path*` },
      ],
    }
  },
};

export default nextConfig;
