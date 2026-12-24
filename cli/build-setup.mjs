import { X509Certificate } from 'node:crypto'
import { lookup } from 'node:dns/promises'
import { isIP } from 'node:net'
import { ask } from './prompts.mjs'

const domain=/^(?:[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.)+[a-z]{2,}$/
const list=text=>text.split(/[\s,]+/).filter(Boolean)

export function registryProject(text) {
  const match=/^([a-z0-9.-]+)(?::([1-9]\d{0,4}))?(?:\/[a-z0-9][a-z0-9._-]*)+$/.exec(text)
  if (!match || !domain.test(match[1]) || Number(match[2])>65535)
    throw new Error('Use a private registry project such as registry.example.com/team, without credentials or https://.')
  return {host:match[1],port:Number(match[2] || 443)}
}

export function certificates(text) {
  const pem=/-----BEGIN CERTIFICATE-----[^-]+-----END CERTIFICATE-----/g
  const bundle=text.match(pem)
  if (!bundle || text.replace(pem,'').trim() || !bundle.every(cert=>new X509Certificate(cert).ca))
    throw new Error('Supply public CA certificates only. Never put keys in Helm values.')
  return bundle.join('\n')
}

export function mirrors(text,blocked) {
  const seen=new Set()
  return list(text).map(entry=>{
    const [host,ip,...extra]=entry.split('=')
    if (!domain.test(host) || seen.has(host) || isIP(ip)!==4 || extra.length)
      throw new Error('Use one mirror.example.com=IPv4 entry per host.')
    if (blocked.has(ip) || blocked.has(host) || /^(0|127|169\.254|22[4-9]|23\d|24\d|25\d)\./.test(ip))
      throw new Error('Use dedicated mirror addresses, separate from internal services and the push registry.')
    seen.add(host)
    return {host,ip}
  })
}

export function apiDestinations(service,slices) {
  const ips=service.spec.clusterIPs || [service.spec.clusterIP]
  const targets=ips.map(ip=>({ip,port:443}))
  for (const slice of slices.items) {
    const port=slice.ports.find(p=>p.name==='https' && p.protocol==='TCP')?.port
    for (const endpoint of slice.endpoints)
      for (const ip of endpoint.addresses) targets.push({ip,port})
  }
  if (targets.length===ips.length || targets.some(t=>!isIP(t.ip) || !Number.isInteger(t.port) || t.port<1 || t.port>65535))
    throw new Error('Cannot determine Kubernetes API addresses. Use a reviewed Helm values file.')
  return targets
}

async function addresses(host) {
  let defaults=[]
  try { defaults=(await lookup(host,{all:true})).map(row=>row.address) } catch { /* Split DNS may only work inside the cluster. */ }
  for (;;) {
    const ips=list(await ask('Controller access to '+host+' (IP addresses)',defaults.join(', ')))
    if (ips.length && ips.every(ip=>isIP(ip))) return ips
    console.error('Enter exact IP addresses reachable from the cluster, separated by commas.')
  }
}

export function buildProfile(openshift,repositoryPrefix) {
  registryProject(repositoryPrefix)
  return {
    isolation:{profile:'hardened',runtimeClassName:openshift?'kata':'gvisor'},
    builds:{enabled:true,requireSourceApproval:true,allowExternalImages:false,
      ...(openshift?{openShiftSandbox:true,kataFileCapabilities:true}:{}),
      repositoryPrefix,pushSecret:'build-push',pullSecret:'build-pull'}
  }
}

// The Service port and the port seen by the network policy may differ.
export function targetPort(service,port,get) {
  const match=service.spec.ports.find(p=>p.port===port && p.protocol==='TCP')
  if (!match) throw new Error('Check the HTTPS port on the Service.')
  if (Number.isInteger(match.targetPort)) return match.targetPort
  const {namespace,name}=service.metadata
  const slices=get(namespace,'endpointslices','-l','kubernetes.io/service-name='+name)
  const ports=new Set(slices.items.flatMap(slice=>slice.ports.filter(p=>
    p.protocol==='TCP' && (p.name || '')===(match.name || '')).map(p=>p.port)))
  const [target]=ports
  if (ports.size!==1 || !Number.isInteger(target))
    throw new Error('Expected one HTTPS target port for '+namespace+'/'+name+'. Check the EndpointSlices or use a Helm values file.')
  return target
}

export async function connectBuilder(values,get) {
  const {builds:b,coreIngress:{host},ingressPeer:peer}=values
  const registry=registryProject(b.repositoryPrefix)
  if (registry.host===host) throw new Error('Use a dedicated registry hostname separate from Core.')
  const targets=apiDestinations(get('default','service','kubernetes'),
    get('default','endpointslices','-l','kubernetes.io/service-name=kubernetes'))
  const routes=get(peer.namespaceLabels['kubernetes.io/metadata.name'],'services').items
    .filter(s=>isIP(s.spec.clusterIP) && Object.entries(peer.podLabels).every(([k,v])=>s.spec.selector?.[k]===v)
      && s.spec.ports.some(p=>p.port===443 && p.protocol==='TCP'))
  if (routes.length===1) {
    b.ingressIP=routes[0].spec.clusterIP
    b.ingressPort=targetPort(routes[0],443,get)
    targets.push({ip:b.ingressIP,port:443})
    console.log('Core via ingress  '+b.ingressIP+':443 → port '+b.ingressPort)
  } else {
    for (const ip of await addresses(host)) targets.push({ip,port:443})
  }
  const internal=registry.host.match(/^([a-z0-9-]+)\.([a-z0-9-]+)\.svc(?:\.cluster\.local)?$/)
  if (internal) {
    const resource=get(internal[2],'service',internal[1])
    const service=resource.spec
    const port=targetPort(resource,registry.port,get)
    if (!isIP(service.clusterIP) || !Object.keys(service.selector || {}).length)
      throw new Error('Check the registry Service or supply explicit routes in a Helm values file.')
    targets.push({ip:service.clusterIP,port:registry.port})
    b.controllerEgress=[{namespace:internal[2],podLabels:service.selector,port}]
  } else {
    for (const ip of await addresses(registry.host)) targets.push({ip,port:registry.port})
  }
  b.controllerEgress ??= []
  for (const {ip,port} of targets)
    b.controllerEgress.push({cidr:ip+(isIP(ip)===4?'/32':'/128'),port})
  const blocked=new Set([host,registry.host,...targets.map(t=>t.ip)])
  console.log('Build jobs only reach approved, read-only mirrors over HTTPS. Leave blank for offline builds.')
  for (;;) {
    const input=await ask('Mirrors (host=IPv4, separated by commas)')
    try { b.https=mirrors(input,blocked); break }
    catch (error) { console.error(error.message) }
  }
  console.log('Controller routes  '+b.controllerEgress.map(r=>(r.cidr ?? r.namespace+'/'+JSON.stringify(r.podLabels))+':'+r.port).join(', '))
  console.log('Build network  '+(b.https.map(m=>m.host+'='+m.ip+':443').join(', ') || 'offline'))
}
