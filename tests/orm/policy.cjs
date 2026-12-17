const assert = require("node:assert/strict")
const fs = require("node:fs")
const file = "governance.json"
const config = JSON.parse(fs.readFileSync(file))
const tables = {claims:["expenses","receipts"],procurement:["requests"],support:["tickets"],inventory:["items"]}
assert.deepEqual(Object.keys(config.tables).sort(),tables[config.appId])
for (const [table, policy] of Object.entries(config.tables)) {
  assert.equal(policy.owner, "owner_id")
  const receipt = table === "receipts"
  policy.select = receipt ? ["expense_id"] : ["reference","status"]
  policy.insert = ["owner_id", receipt ? "expense_id" : "reference"]
  // Prisma materializes this business timestamp even when @default(now()) is present.
  if (table === "requests") { policy.select.push("requested"); policy.insert.push("requested") }
  if (!receipt) policy.update = ["status"]
}
fs.writeFileSync(file, JSON.stringify(config,null,2))
