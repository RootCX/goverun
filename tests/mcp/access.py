from people import request


def configure(base, admin, people):
    def roles(path, **args):
        return request(base, "/api/v1/roles" + path, args, admin.access)

    invoke = ["app:mcp.pilot.finance:invoke", "app:mcp.pilot.travel:invoke"]
    roles(
        "",
        name="travel_review",
        permissions=invoke
        + [
            "app:mcp_expenses:invoke",
            "app:mcp_expenses:expense.read.own",
            "app:mcp_expenses:mcp:expenses.read",
        ],
    )
    for addr in [p.email for p in people] + [
        "agent+mcp.pilot.finance@localhost",
        "agent+mcp.pilot.travel@localhost",
    ]:
        roles("/assign", role="travel_review", email=addr)
    roles("/assign", role="mcp_expenses_writer", email="agent+mcp.pilot.finance@localhost")
