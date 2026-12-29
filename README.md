# Goverun

Goverun is a self-hosted server for internal apps and AI agents. You decide what each person can read or change. An agent acting for you can’t exceed your permissions.

## Getting started

**macOS and Linux**

```sh
curl -fsSL https://goverun.com/install.sh | sh
```

**Windows PowerShell**

```powershell
irm https://goverun.com/install.ps1 | iex
```

To try it locally, start Docker with Linux containers and Compose 2.33.1 or later. Keep ports `9100` and `9101` free.

```sh
goverun up
```

Choose **Docker Compose** and follow the prompts to create your account.

- **Try a demo app** opens [Expenses](./examples/expenses). Add a €42 train ticket, then give a second user permission to submit expenses. They can add a taxi receipt. Your train ticket stays private.
- **Deploy my app** asks for the folder with your [Dockerfile](./examples/hello-rust/Dockerfile). Your app must listen on `0.0.0.0:8080` inside the container.

## For teams

Already have a Goverun server? Run `goverun deploy` from your Git repository. The first time, choose **Your organization**.

To set up a shared server, choose **Kubernetes** or **OpenShift** in `goverun up`.

[goverun.com](https://goverun.com) · [Apache 2.0](./LICENSE.md)
