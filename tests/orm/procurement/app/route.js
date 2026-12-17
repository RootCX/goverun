import { PrismaClient } from '@prisma/client'

export const dynamic = 'force-dynamic'
let pool
function client() {
  const url = new URL(process.env.DATABASE_URL)
  url.searchParams.set('pgbouncer','true')
  url.searchParams.set('connection_limit','8')
  return pool ??= new PrismaClient({datasourceUrl:url.href})
}

export async function POST(request) {
  const {op, target} = await request.json()
  const owner_id = request.headers.get('x-goverun-user')
  const ticket = request.headers.get('x-goverun-ticket')
  try {
    const data = await client().$transaction(async db => {
      const [{pid}] = op === 'unbound' ? await db.$queryRaw`SELECT pg_backend_pid() AS pid`
        : await db.$queryRaw`SELECT pooled.bind(${ticket}) AS pid`
      const table = db.requisition
      if (op === 'secret') await table.findMany({select:{tenant:true}})
      if (op === 'cross') {
        const {count} = await table.updateMany({where:{owner_id:target},data:{status:'changed'}})
        return {changed:count}
      }
      if (['create','wrong','rollback'].includes(op)) {
        await table.create({data:{owner_id:target || owner_id,reference:'new-'+owner_id},select:{id:true}})
        if (op === 'rollback') throw new Error('test rollback')
      }
      const rows = await table.findMany({select:{owner_id:true}})
      return {pid,owners:rows.map(r => r.owner_id)}
    }, {maxWait:15000,timeout:10000})
    return Response.json(data)
  } catch (error) {
    if (error.message === 'test rollback') return Response.json({}, {status:409})
    const denied = /42501|row-level security|permission denied/i.test(error.message) || error.code === 'P1010'
    if (!denied) console.error(error.name,error.code)
    return Response.json({}, {status:denied ? 403 : 500})
  }
}
