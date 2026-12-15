import { createRoot } from "react-dom/client"
import { BrowserRouter, Route, Routes } from "react-router-dom"
import { AuthGate, RuntimeProvider } from "@rootcx/sdk"
import { TooltipProvider } from "@rootcx/ui"
import { appId } from "../manifest.json"
import App from "./App"
import "./globals.css"

createRoot(document.getElementById("root")!).render(
  <BrowserRouter basename={import.meta.env.BASE_URL}>
    <RuntimeProvider baseUrl={window.location.origin}>
      <TooltipProvider>
        <AuthGate
          renderLoading={() => <p role="status" className="p-8">Signing in…</p>}
          renderForm={() => (
            <main className="mx-auto max-w-lg space-y-3 px-6 py-24">
              <h1 className="text-xl font-semibold">Sign in to {appId}</h1>
              <p>Run this command in the Goverun directory and open the one-time link.</p>
              <pre className="rounded-lg bg-muted p-4">./goverun login {appId}</pre>
            </main>
          )}
        >
          {({ user }) => (
            <Routes>
              <Route path="*" element={<App user={user} />} />
            </Routes>
          )}
        </AuthGate>
      </TooltipProvider>
    </RuntimeProvider>
  </BrowserRouter>,
)
