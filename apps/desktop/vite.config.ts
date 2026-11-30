import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  // Keeps Rust's errors in view during `tauri dev`.
  clearScreen: false,
  server: {
    // tauri.conf.json's `devUrl`.
    port: 1420,
    strictPort: true,
    watch: { ignored: ["**/src-tauri/**"] },
  },
});
