import tailwindcss from "@tailwindcss/vite"
import react from "@vitejs/plugin-react"
import { defineConfig } from "vite"
import { fileURLToPath } from "node:url"

export default defineConfig({
  base: "./",
  build: {
    assetsInlineLimit: 0,
    // Keep the embedded asset names stable for the offline --check-assets smoke test.
    rollupOptions: {
      output: {
        entryFileNames: "assets/panel.js",
        assetFileNames: "assets/[name][extname]",
      },
    },
    target: "safari15.4",
  },
  plugins: [react(), tailwindcss()],
  resolve: {
    alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) },
  },
})
