// Loopback-only test identity provider. Keys die with the pod.
import { createServer } from "node:http";
import { generateKeyPairSync, sign } from "node:crypto";
const issuer = "http://127.0.0.1:9340";
const {privateKey, publicKey} = generateKeyPairSync("rsa", {modulusLength:2048});
const encode = value => Buffer.from(JSON.stringify(value)).toString("base64url");
const kid = "fixture";
function token(aud) {
  const now = Math.floor(Date.now()/1000);
  const claims = {iss:issuer, sub:"qualification-user", email:"oidc-user@poc.invalid",
    email_verified:true, aud, iat:now, exp:now+60};
  const data = encode({alg:"RS256",typ:"JWT",kid})+"."+encode(claims);
  return data+"."+sign("RSA-SHA256",Buffer.from(data),privateKey).toString("base64url");
}
const discovery = {issuer, authorization_endpoint:issuer+"/authorize", token_endpoint:issuer+"/token",
  jwks_uri:issuer+"/keys", response_types_supported:["code"], subject_types_supported:["public"],
  id_token_signing_alg_values_supported:["RS256"]};
createServer((req,res)=>{
  const reply = (code,value) => { res.writeHead(code,{"Content-Type":"application/json"}); res.end(JSON.stringify(value)); };
  switch (req.url) {
    case "/.well-known/openid-configuration": return reply(200,discovery);
    case "/keys": return reply(200,{keys:[{...publicKey.export({format:"jwk"}),kid,alg:"RS256",use:"sig"}]});
    case "/employee": return reply(200,token("rootcx-qualification"));
    case "/other-client": return reply(200,token("other-test-client"));
    default: return reply(404,{});
  }
}).listen(9340,"127.0.0.1");
