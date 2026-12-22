import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// The gateway serves the bundle under /console, so every asset URL is built
// for that base. In development the control API is proxied to the gateway.
export default defineConfig({
  base: "/console/",
  plugins: [react()],
  build: {
    outDir: "dist",
    emptyOutDir: true,
  },
  server: {
    proxy: {
      "/console-api": "http://127.0.0.1:8001",
      "/admin": "http://127.0.0.1:8001",
    },
  },
});
