# Connect an assistant

First identify the intended authority. Keep the existing app, identity provider, model and network policy intact. Use a disposable tenant for verification unless the operator authorizes a specific target.

## Personal connection

- Ask for the operator-approved HTTPS Core origin and OAuth registration only if missing. Use the client's remote Streamable HTTP settings for `/mcp`, a private account and the registered callback. Start with `mcp:read`.
- Never supply a shared API key, project token, browser cookie, pasted bearer or user ID. Never authorize from a shared channel on behalf of the creator. Have the employee complete browser sign-in and consent privately. Leave existing accounts and grants untouched.
- Check `list_operations` before using a tool. Test `list_own` with synthetic rows under two independent accounts. Compare the raw result and approved fields before inference. Verify that an unauthorized write fails with no effect in storage. Confirm revocation from the server with the owner using `goverun connections`. A successful client logout alone is insufficient.
- For an authorized creation, use `create_own` with the exact operation, permitted values and one request UUID per intent. Reuse that UUID on transport retries. Pending requests require an independent Core decision. Never approve your own task or reuse another person's credentials.

## Hosted execution

- Treat acting as an MCP client and accepting a task from Core as separate capabilities. Check the actual release and configuration. Do not fork the agent, teach it to pass an identity, or add a user-to-token table.
- An operator must approve the endpoint, model, tools, data fields, outcomes, workload roles and child edges. The workload must suspend at each proposed function call, accept a function output from Core, and return a configured outcome. The only supported proposals are `list_own` and `invoke_agent`. Disable ambient tools, shared memory, independent access to protected resources and unapproved network paths.
- Verify that only the configured entry can be invoked. Check a child call, the independent signer's separate action, concurrent users, a role withdrawal while waiting and a revoked parent after reconnect. Ask the operator to check `goverun connections trace TRACE --json` when you lack audit access.
- If the agent executes a tool internally, depends on shared user credentials or cannot return a proposal, stop. Explain which contract failed and which client-only use was verified. Do not claim that a compatible protocol proves an integration with a particular vendor or that a tool receipt proves an external payment.
