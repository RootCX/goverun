import { createServer } from 'node:http'

createServer((req, res) => {
  res.setHeader('content-type', 'application/json')
  res.end(JSON.stringify({
    user: req.headers['x-goverun-user'],
    email: req.headers['x-goverun-email'],
    sql: Boolean(process.env.DATABASE_URL || process.env.JDBC_URL)
  }))
}).listen(8080, '0.0.0.0')
