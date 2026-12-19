import { createServer } from 'node:http'

createServer((request, response) => {
  const email = request.headers['x-goverun-email']
  response.writeHead(200, { 'Content-Type': 'text/plain; charset=utf-8' })
  response.end(`Hello, ${email}!\n`)
}).listen(8080, '0.0.0.0')
