import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

export default defineConfig({
  plugins: [react(), tailwindcss()],
  clearScreen: false,
  build: {
    rollupOptions: {
      output: {
        manualChunks(id) {
          if (/node_modules[\\/](react-markdown|remark[^\\/]*|micromark[^\\/]*|mdast[^\\/]*|hast[^\\/]*)[\\/]/.test(id)) {
            return "markdown";
          }
        },
      },
    },
  },
  server: {
    port: 1420,
    strictPort: true,
  },
});
