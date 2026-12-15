import { defineConfig } from "vite"
import react from "@vitejs/plugin-react"
import tailwindcss from "@tailwindcss/vite"
import { appId } from "./manifest.json"

export default defineConfig({ base: `/apps/${appId}/`, plugins: [react(), tailwindcss()] })
