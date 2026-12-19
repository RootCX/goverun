const assert = require("node:assert/strict")
const fs = require("node:fs")

const readOnly = select => ({select,insert:[],update:[],delete:false})
const privateTable = (fields, update=[], remove=false) => ({
  scope:"mapped", owner:"customer_id", select:fields,
  insert:["customer_id", ...fields], update, delete:remove
})
const tables = {
  product_information: {
    scope:"shared",
    ...readOnly(["product_name","product_info","product_category","product_img_url","discount_product_price","mrp_product_price"])
  },
  users: {scope:"mapped",owner:"id", importOnly:["password","created_at"], ...readOnly(["email","name","is_oauth_user"])},
  cart: privateTable(["product_id","quantity"], ["quantity"], true),
  orders: privateTable(["status","payment_id","order_date","order_total_price"]),
  order_item: {
    scope:"parent", owner:"order_id", select:["product_id","quantity","price"],
    insert:["order_id","product_id","quantity","price"], update:[], delete:false
  },
  shipping_detail: privateTable(["First_Name","Last_Name","Email","Shipping_Address","City","State","Pin_Code"]),
  user_wishlist: privateTable(["product_id","in_wishlist"], ["in_wishlist"]),
}
const file = "governance.json"
const draft = JSON.parse(fs.readFileSync(file))
assert.equal(draft.version,2)
assert.equal(draft.appId,"shop")
assert.deepEqual(Object.keys(draft.tables).sort(),Object.keys(tables).sort())
for (const rule of Object.values(draft.tables)) {
  assert.deepEqual(rule,{scope:"",owner:"",...readOnly([])})
}

const seed = (file,table,rows) => fs.writeFileSync(file, JSON.stringify({table,rows}),{flag:"wx",mode:0o600})
seed("products.json","product_information",["Notebook","Pencil"].map((name,i)=>({
  id:i+1, product_name:name, product_info:"Synthetic", product_category:"Stationery",
  product_img_url:"/fixture.png",discount_product_price:10+i,mrp_product_price:12+i
})))
seed("users.json","users",Array.from({length:200},(_,i)=>({
  password:"!disabled", created_at:"2001-01-01T00:00:00Z",
  id:i+1, name:i===41?"Paul":"Customer "+(i+1), email:"customer"+(i+1)+"@example.test", is_oauth_user:false
})))
fs.writeFileSync(file,JSON.stringify({...draft,tables},null,2)+"\n")
