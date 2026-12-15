"""Integration app. The business query deliberately leaves row filtering to PostgreSQL."""
import asyncio
import os
from aiohttp import web
from sqlalchemy import create_engine, text
from sqlalchemy.exc import DBAPIError

app = web.Application(client_max_size=65 * 1024**2)
routes = web.RouteTableDef()
db = create_engine(os.environ["DATABASE_URL"], pool_size=8, max_overflow=0)
schema = os.environ["GOVERUN_APP"]


@routes.get("/")
async def home(req):
    h = req.headers
    reply = web.json_response({"user": h["X-Goverun-Email"], "host": h["Host"],
        "cookies": sorted(req.cookies), "authorization": "Authorization" in h,
        "query": req.query.get("value"), "trace": h["X-Goverun-Trace"]})
    reply.set_cookie("theme", "light")
    reply.set_cookie("goverun", "reserved")
    reply.set_cookie("parent", "denied", domain="localhost")
    return reply


@routes.get("/redirect")
async def redirect(req):
    raise web.HTTPFound(location="/?value=ok")


@routes.get("/stream")
async def stream(req):
    response = web.StreamResponse(headers={"Content-Type": "text/event-stream"})
    await response.prepare(req)
    for i in range(80):
        await response.write(f"data: {i}\n\n".encode())
        await asyncio.sleep(.2)
    return response


@routes.post("/file")
async def upload(req):
    if req.content_type == "multipart/form-data":
        reader = await req.multipart()
        field = await reader.next()
        return web.Response(body=bytes(await field.read()))
    return web.Response(body=await req.read(), content_type="application/octet-stream")


@routes.get("/ws")
async def socket(req):
    ws = web.WebSocketResponse()
    await ws.prepare(req)
    async for msg in ws:
        await ws.send_str(msg.data)
    return ws


def query(ticket, owner, write):
    with db.begin() as conn:
        pid = conn.scalar(text("select pooled.bind(:ticket)"), {"ticket": ticket})
        if write:
            conn.execute(text(f'insert into "{schema}".tasks(owner_id,title,done) values (:owner,:title,false)'),
                         {"owner": owner, "title": owner})
        rows = conn.execute(text(f'select owner_id::text from "{schema}".tasks')).scalars().all()
        return {"pid": pid, "owners": rows}


@routes.get("/tasks")
@routes.post("/tasks")
async def tasks(req):
    try:
        data = await asyncio.to_thread(query, req.headers["X-Goverun-Ticket"],
                                       req.headers["X-Goverun-User"], req.method == "POST")
        return web.json_response(data)
    except DBAPIError as e:
        if e.orig.pgcode == "42501":
            raise web.HTTPForbidden()
        raise


app.add_routes(routes)
web.run_app(app, port=8080, access_log=None)
