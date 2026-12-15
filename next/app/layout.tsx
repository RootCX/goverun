import "./globals.css"

export const metadata = { title: "Release checklist" }

export default function RootLayout({ children }: { children: React.ReactNode }) {
  return <html lang="en"><body>{children}</body></html>
}
