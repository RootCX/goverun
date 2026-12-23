import { spawnSync } from 'node:child_process'
import { existsSync, readFileSync, statSync } from 'node:fs'
import { homedir } from 'node:os'
import { join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { ask, choose, confirm } from './prompts.mjs'
import { launcher, safe } from './display.mjs'
import { appId } from './local.mjs'
import { buildProfile, certificates, connectBuilder } from './build-setup.mjs'
import { coreOrigin } from './remote.mjs'

const docs='https://github.com/RootCX/goverun/tree/main/deploy/onprem'
const expand = path => resolve(path.startsWith('~/') ? join(homedir(),path.slice(2)) : path)
const label = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/

function execute(cmd,args,input,timeout=45000) {
  const result=spawnSync(cmd,args,{input,encoding:'utf8',timeout,
    stdio:['pipe','pipe','inherit'],maxBuffer:8*1024*1024})
  if (result.error?.code==='ENOENT') throw new Error('Install '+cmd+' and try again.')
  if (result.error) throw result.error
  if (result.status!==0) throw new Error(cmd+' failed. Check the message above before continuing.')
  return result.stdout?.trim()
}

async function field(title, fallback, valid) {
  for (;;) {
    const input=await ask(title,fallback)
    if (valid.test(input)) return input
    console.error('Check the value and try again.')
  }
}

async function publicBundle(target) {
  for (;;) {
    const ca=await ask('Public CA bundle for '+target+' (optional PEM file)')
    if (!ca) return ''
    try { return certificates(readFileSync(expand(ca),'utf8')) }
    catch { console.error('Choose a PEM file containing only public CA certificates.') }
  }
}

async function baseValues(openshift) {
  const domain=/^([a-z0-9]([a-z0-9-]*[a-z0-9])?\.)+[a-z]{2,}$/
  const host=await field('Core hostname (e.g. core.example.com)','',domain)
  const apps=await field('App domain (e.g. apps.example.com)','',domain)
  const controller=await field('Ingress class',openshift?'openshift-default':'traefik',label)
  const namespace=await field('Ingress controller namespace',openshift?'openshift-ingress':'ingress-system',label)
  const selector=await field('Controller pod label (key=value)',openshift?
    'ingresscontroller.operator.openshift.io/deployment-ingresscontroller=default':'app.kubernetes.io/name=traefik',
    /^[\w./-]+=[\w.-]+$/)
  console.log('For a registry inside the cluster, use SERVICE.NAMESPACE.svc:PORT/PROJECT.')
  let profile
  for (;;) {
    const prefix=await ask('Private registry project (e.g. registry.example.com/team)')
    try { profile=buildProfile(openshift,prefix); break }
    catch (error) { console.error(error.message) }
  }
  return tenantValues(openshift,profile,{host,apps,controller,namespace,selector})
}

export function tenantValues(openshift,profile,{host,apps,controller,namespace,selector}) {
  const [key,value]=selector.split('=')
  const ingressPeer={namespaceLabels:{'kubernetes.io/metadata.name':namespace},podLabels:{[key]:value}}
  return {
    ...profile,
    ...(openshift?{podIdentity:'assigned',global:{dns:{namespace:'openshift-dns',podLabels:{'dns.operator.openshift.io/daemonset-dns':'default'},port:5353}}}:{}),
    delivery:true,nativeAuthSecret:'goverun-enrollment',nativeAuthOrigin:'https://'+host,
    coreIngress:{host,className:controller,tlsSecret:'core-tls'},ingressPeer,
    webIngress:{domain:apps,className:controller,tlsSecret:'wildcard-apps',perApp:openshift,...ingressPeer}
  }
}

// Let the bundled chart and Helm parse and validate the same bytes we will install.
function preview(chart,namespace,values,openshift) {
  const {config:v}=JSON.parse(execute('helm',['install','goverun',chart,'--namespace',namespace,
    '--dry-run=client','-o','json','-f','-'],values))
  if (!v?.coreIngress?.host || !v.webIngress?.domain || !v.delivery || v.localImages || v.maintenance ||
      (v.components && v.components!=='all')) throw new Error('Use a single-cluster tenant with HTTPS, app delivery and pinned images. See '+docs)
  if (!!v.cloudNativePG!==!!v.database?.enabled || !!v.replicatedCore!==!!v.database?.enabled)
    throw new Error('For replication, enable database.enabled, cloudNativePG and replicatedCore together.')
  if (openshift && v.podIdentity!=='assigned') throw new Error('OpenShift needs podIdentity set to assigned. See '+docs+'#openshift')
  if (v.builds?.enabled && (!v.builds.requireSourceApproval || (openshift && !v.builds.openShiftSandbox)))
    throw new Error('Enable independent source approval and configure a supported build sandbox. See '+docs+'#enable-source-builds')
  if (v.nativeAuthSecret && v.nativeAuthSecret!=='goverun-enrollment')
    throw new Error('Use the goverun-enrollment Secret for a new organization.')
  const server=coreOrigin(v.nativeAuthSecret?v.nativeAuthOrigin:'https://'+v.coreIngress.host)
  if (server.protocol!=='https:' || server.hostname!==v.coreIngress.host) throw new Error('Use the HTTPS Core ingress address.')
  return {server:server.origin,config:v}
}

async function ready(server) {
  for (let i=0;i<10;i++) {
    try {
      const response=await fetch(server+'/ready',{redirect:'error',signal:AbortSignal.timeout(3000)})
      if (response.ok && (await response.json()).ready===true) return
    } catch { /* Ingress and DNS can lag behind Helm readiness. */ }
    await sleep(2000)
  }
  throw new Error('Helm finished, but '+server+'/ready is unavailable. Check DNS, TLS and ingress before signing in.')
}

function prerequisites() {
  if (process.env.HELM_KUBEAPISERVER || process.env.HELM_KUBEINSECURE_SKIP_TLS_VERIFY || process.env.HELM_KUBETOKEN)
    throw new Error('Remove Helm connection overrides and use the selected kubeconfig.')
  const tools=[
    ['python3',['-c','import sys; sys.exit(sys.version_info < (3,11))'],'Python 3.11+'],
    ['openssl',['version'],'OpenSSL'],
    ['helm',['version','--short'],'Helm'],
    ['kubectl',['version','--client'],'kubectl']
  ]
  const missing=tools.filter(([cmd,args])=>spawnSync(cmd,args,{timeout:10000}).status!==0)
  if (missing.length) throw new Error('Install '+missing.map(t=>t[2]).join(', ')+' on this computer, then run '+launcher+' again.')
}

export async function install({run,root,version}) {
  const platform=await choose('Which platform runs your cluster?',[['Kubernetes'],['OpenShift']])
  if (platform<0) return
  const openshift=platform===1
  const chart=join(root,'operator/goverun.tgz')
  if (!existsSync(chart)) throw new Error('Run the packaged Goverun CLI to install its bundled chart.')
  console.log('Use a dedicated namespace, persistent storage, HTTPS ingress and a network plugin that enforces NetworkPolicies.')
  console.log('For Git builds, prepare a private registry project, read-only dependency mirrors and '+(openshift?'Kata.':'gVisor.'))
  console.log('You need Helm, kubectl, Python 3.11+ and OpenSSL.\n'+docs+'#install-a-tenant')
  prerequisites()
  const config=expand(await ask('Kubeconfig',process.env.KUBECONFIG || join(homedir(),'.kube/config')))
  if (!statSync(config,{throwIfNoEntry:false})?.isFile()) throw new Error('Select one trusted kubeconfig file.')
  const contexts=execute('kubectl',['--kubeconfig',config,'config','get-contexts','-o','name']).split('\n').filter(Boolean)
  if (!contexts.length) throw new Error('Your kubeconfig has no contexts.')
  console.log('Available contexts  '+contexts.map(safe).join(', '))
  const context=await ask('Cluster context',contexts.length===1?contexts[0]:'')
  if (!contexts.includes(context) || safe(context)!==context || context.startsWith('-')) throw new Error('Choose a listed cluster context.')
  const ns=await field('Dedicated namespace','goverun',label)
  if (/^(default|kube|openshift)(-|$)/.test(ns)) throw new Error('Choose a dedicated namespace outside the system namespaces.')
  const cluster=['--kubeconfig',config,'--context',context]
  const options=[...cluster,'--namespace',ns]
  const kubectl=(...args)=>execute('kubectl',[...options,...args])
  const profile=await choose('How would you like to configure Goverun?',[
    ['Set up a new organization','Passkeys and isolated Git builds with '+(openshift?'Kata':'gVisor')+'. Requires a private registry.'],
    ['Use a Helm values file','Use your own network settings, SSO or replication.']
  ])
  if (profile<0) return
  const file=profile===1 && expand(await ask('Helm values file','tenant.yaml'))
  if (file && !statSync(file,{throwIfNoEntry:false})?.isFile()) throw new Error('Select a Helm values file. See '+docs+'#configure-https')
  const guided=file?null:await baseValues(openshift)
  const pki=join(resolve(process.env.GOVERUN_HOME || join(homedir(),'.goverun')),'pki',ns)
  console.log('\nGoverun '+version+'  ·  '+context+' / '+ns)
  if (guided) {
    console.log('Core  https://'+guided.coreIngress.host+'\nApps  *.'+guided.webIngress.domain)
    console.log('Git builds  '+guided.isolation.runtimeClassName+'  ·  '+guided.builds.repositoryPrefix+'  ·  Independent approval required')
    console.log('The installer reads the API endpoints and ingress Services to propose network rules.')
  }
  if (!await confirm('Check prerequisites on '+context+'?')) return
  if (kubectl('api-versions').split('\n').includes('security.openshift.io/v1')!==openshift)
    throw new Error('Cluster type does not match your selection. Check the context and platform.')
  if (kubectl('get','service','core','--ignore-not-found','-o','name') ||
      kubectl('get','deployment','core','--ignore-not-found','-o','name'))
    throw new Error('Core already exists here. Connect to your organization or follow '+docs+'#upgrade-and-rotate-credentials')
  if (guided) {
    const get=(namespace,...args)=>JSON.parse(execute('kubectl',[...cluster,'-n',namespace,'get',...args,'-o','json']))
    const runtime=guided.isolation.runtimeClassName
    const handler=JSON.parse(kubectl('get','runtimeclass',runtime,'-o','json')).handler
    if (openshift ? handler!=='kata' : !['runsc','gvisor'].includes(handler))
      throw new Error('Check the '+runtime+' RuntimeClass handler with your platform team. See '+docs+'#enable-source-builds')
    await connectBuilder(guided,get)
    const builds=guided.builds
    if (builds.https.length) builds.caBundle=await publicBundle('build mirrors')
    builds.controllerCA=await publicBundle('Core and registry')
  }
  const values=file ? readFileSync(file) : JSON.stringify(guided)
  const {server,config:v}=preview(chart,ns,values,openshift)
  const native=!!v.nativeAuthSecret
  if (file) {
    const runtimes=new Set()
    if (v.isolation?.profile==='hardened') runtimes.add(v.isolation.runtimeClassName)
    if (v.builds?.enabled) runtimes.add(v.builds.runtimeClassName || v.isolation?.runtimeClassName)
    for (const runtime of runtimes) kubectl('get','runtimeclass',runtime,'-o','name')
    console.log('Core  '+server+'\nApps  *.'+v.webIngress.domain)
  }
  console.log('Private keys  '+safe(pki))
  console.log('Identity  '+(native?'Passkeys':'SSO')+'  ·  Source builds  '+(v.builds?.enabled?'enabled':'disabled'))
  if (v.builds?.enabled || v.isolation?.profile==='hardened')
    console.log('This profile installs cluster-wide admission policies. Review your runtime and namespace permissions first.')
  if (v.builds?.kataFileCapabilities) console.log('Kata overrides will be reserved for '+ns+'-builds across the cluster.')
  if (guided) {
    if (openshift) console.log('Confirm that no other namespace needs Kata overrides. '+docs+'#build-on-the-same-openshift-cluster')
    if (!await confirm('Have you verified network policy enforcement, sandbox isolation and the listed routes?')) return
  }
  const types=new Map([[v.coreIngress.tlsSecret,'kubernetes.io/tls'],[v.webIngress.tlsSecret,'kubernetes.io/tls']])
  if (v.identitySecret) types.set(v.identitySecret,'')
  if (v.builds?.enabled) for (const name of [v.builds.pushSecret,v.builds.pullSecret]) types.set(name,'kubernetes.io/dockerconfigjson')
  for (const name of types.keys()) {
    if (!name || !/^[a-z0-9][a-z0-9.-]*$/.test(name)) throw new Error('Check the Secret names in your Helm values.')
  }
  console.log('Point both DNS names at your ingress controller. Prepare these Secrets in '+ns+'\n'+[...types.keys()].join(', '))
  if (guided) console.log('Use separate registry credentials. Give build-push write access to this project only and build-pull read-only access.')
  if (!await confirm('Prepare the namespace and create Goverun credentials?')) return
  const bootstrap=['operator','bootstrap',...options,'--pki',pki,...(native?['--enroll']:[]),
    ...(v.database?.enabled?['--replicated']:[]),...(v.directApi?['--direct']:[])]
  await run(bootstrap)
  for (;;) {
    const missing=[]
    for (const [name,type] of types) {
      const found=kubectl('get','secret',name,'--ignore-not-found','-o','jsonpath={.type}')
      if (!found || (type && found!==type)) missing.push(name+'  '+type)
    }
    if (!missing.length) break
    console.log('Provision these Secrets in '+ns+' from another terminal. Keep the private keys out of Helm values.\n'+missing.join('\n'))
    if (!await confirm('Check again?')) return console.log('Namespace prepared. Keep '+safe(pki)+' and repeat this setup when ready.')
  }
  if (!await confirm('Install Goverun in '+context+' / '+ns+' with Helm?')) return console.log('Namespace prepared. Helm did not run.')
  console.log(v.builds?.enabled?'Starting Core, PostgreSQL and a test build in the sandbox…':'Starting Core and PostgreSQL…')
  execute('helm',['install','goverun',chart,'--kubeconfig',config,'--kube-context',context,
    '--namespace',ns,'-f','-','--wait','--timeout','10m'],values,660000)
  if (v.builds?.enabled) {
    kubectl('rollout','status','deployment/goverun-builder','--timeout=30s')
    console.log('Build worker ready. Registry publication is checked on the first approved deployment.')
  }
  const action=native?'setup':'login'
  if (native) console.log('Read your installation key privately from '+safe(join(pki,'installation-key'))+'.')
  try { await ready(server) }
  catch (error) { throw new Error(error.message+' Then run '+launcher+' '+action+' --server '+server) }
  console.log('Goverun is ready at '+server)
  if (!v.builds?.enabled) console.log('To deploy from Git, enable source builds. '+docs+'#enable-source-builds')
  if (!await confirm(native?'Create your administrator account now?':'Sign in now?'))
    return console.log('Continue with '+launcher+' '+action+' --server '+server)
  await run([action,'--server',server])
  if (v.builds?.enabled && await confirm('Prepare your first app for Git deployments?'))
    return prepareApp(run,bootstrap,server,native)
  console.log('Prepare an app and grant deployment access  '+docs+'#prepare-delivery')
}

async function prepareApp(run,bootstrap,server,native) {
  let app
  for (;;) {
    const input=await ask('App ID (e.g. portal)')
    try { app=appId(input);break } catch (error) { console.error(error.message) }
  }
  const role=app+'-deployers'
  console.log('The role '+role+' can submit '+app+' for review. It grants no access to app data.')
  if (!await confirm('Provision the app certificate and create this role?')) return
  await run([...bootstrap,'--app',app])
  await run(['roles','create',role,'admin:workloads.deploy:'+app,'--server',server])
  console.log('Share the server URL '+server+' and app ID '+app+' with the developer.')
  console.log('From the Git checkout, run '+launcher+' deploy and choose your organization.')
  console.log('Approve each build from an independent checkout  '+docs+'#approve-the-image')
  console.log('Grant app access separately after deployment  '+docs+'#grant-access')
  const action=await choose('Who will deploy '+app+'?',[
    ...(native?[['Invite a new developer']]:[]),['Grant an existing account access to deploy'],['Decide later']
  ])
  const assign=launcher+' roles assign '+role+' EMAIL --server '+server
  if (action<0 || action===(native?2:1)) return console.log('After sign-in, run '+assign)
  const email=await field('Developer email','',/^(?!-)[^\s@]+@[^\s@]+$/)
  if (native && action===0) {
    if (!await confirm('Invite '+safe(email)+' to '+server+'?')) return
    await run(['users','invite',email,'--server',server])
    console.log('Wait for activation and verify the account. To grant access later, run '+assign)
  }
  if (await confirm('Grant '+safe(email)+' permission to deploy '+app+' now?'))
    await run(['roles','assign',role,email,'--server',server])
}
