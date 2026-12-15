import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";

// The console's own build config sets base "/console/" for the gateway; the
// tests render components directly and do not need it.
export default defineConfig({
  plugins: [react()],
  test: {
    environment: "jsdom",
    setupFiles: ["./src/test/setup.ts"],
    include: ["src/**/*.test.ts", "src/**/*.test.tsx"],
  },
});
