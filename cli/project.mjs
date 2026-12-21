import { spawnSync } from 'node:child_process'
import { createHash, randomUUID } from 'node:crypto'
import { lstatSync, mkdirSync, readFileSync, realpathSync, renameSync, unlinkSync, writeFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { join, resolve, sep } from 'node:path'
import { parseArgs } from 'node:util'
import { appId, directoryId } from './local.mjs'
import { coreOrigin } from './remote.mjs'
import { policy } from './schema.mjs'

// A checkout must never be able to pick the server that receives a session.
function location(project, create = false) {
  const root = realpathSync(project)
  const dir = resolve(process.env.GOVERUN_HOME || join(homedir(), '.goverun'), 'projects')
  if (create) mkdirSync(dir, {recursive:true, mode:0o700})
  const stat = lstatSync(dir, {throwIfNoEntry:false})
  if (stat) {
    const path = realpathSync(dir)
    if (!stat.isDirectory() || stat.mode & 0o077 || (process.getuid && stat.uid !== process.getuid()) ||
        path === root || path.startsWith(root + sep))
      throw new Error('Keep the projects directory private and outside the app.')
  }
  const id = createHash('sha256').update(root).digest('hex')
  return join(dir, id)
}

function validate({server, app, repository}) {
  const origin = coreOrigin(server).origin
  if (process.env.GOVERUN_SERVER !== undefined && coreOrigin(process.env.GOVERUN_SERVER).origin !== origin)
    throw new Error('GOVERUN_SERVER differs from the project server. Check your target before deploying.')
  if (repository !== undefined && (typeof repository !== 'string' || !/^[a-z0-9][a-z0-9.-]*(?::[0-9]{1,5})?(?:\/[a-z0-9][a-z0-9._-]*)+$/.test(repository)))
    throw new Error('Use a repository without a scheme, tag or digest, such as registry.example.com/team/portal.')
  return {server:origin, app:appId(app), repository}
}

export function projectLink(project) {
  const file = location(project)
  const stat = lstatSync(file, {throwIfNoEntry:false})
  if (!stat) return
  if (!stat.isFile() || stat.mode & 0o077 ||
      (process.getuid && stat.uid !== process.getuid()))
    throw new Error('Unsafe project link. Run goverun unlink and keep GOVERUN_HOME outside your app.')
  return validate(JSON.parse(readFileSync(file, 'utf8')))
}

export function linkProject(command, args) {
  if (command === 'unlink') {
    const file = location('.')
    if (args.length) throw new Error('Run goverun unlink from the app directory.')
    if (lstatSync(file, {throwIfNoEntry:false})) unlinkSync(file)
    return console.log('Removed the local deployment link. The server and app are unchanged.')
  }
  if (!args.length) {
    const target = projectLink('.')
    return console.log(target ? target.app+' · '+target.server+' · '+(target.repository ?? 'Goverun build') : 'No company deployment link.')
  }
  const string = {type:'string'}
  const {values} = parseArgs({args, options:{server:string,app:string,repository:string}})
  const declared = policy('.')?.appId
  const target = validate({...values, app:values.app ?? declared ?? directoryId(process.cwd())})
  if (declared && target.app !== declared) throw new Error('The governance policy belongs to another app.')
  const file = location('.', true)
  const current = projectLink('.')
  if (current && Object.keys(target).some(k => current[k] !== target[k]))
    throw new Error('This directory is already linked. Check goverun link and run goverun unlink before switching targets.')
  const tmp = file + '.' + randomUUID()
  writeFileSync(tmp, JSON.stringify(target), {mode:0o600, flag:'wx'})
  renameSync(tmp, file)
  console.log('Linked '+target.app+' to '+target.server+'. Run goverun deploy to deploy the image for your current commit.')
}

// Read Git blobs, never arbitrary working tree paths or symlink targets.
const limit = 16 * 1024 * 1024

function context(run, ref) {
  const tree = run('git', ['ls-tree','-r','-z','-l',ref,'--','.'], 'Cannot read the project tree.', true)
  const files = new TextDecoder('utf-8',{fatal:true}).decode(tree).split('\0').slice(0,-1)
  if (files.length > 4096) throw new Error('Use at most 4096 files in the build context.')
  let size = 0
  const entries = files.map(line => {
    const match = /^(100644|100755) blob ([a-f0-9]{40,64}) +(\d+)\t([^\x00-\x1f\\]+)$/.exec(line)
    if (!match) throw new Error('Goverun builds accept regular files only. Remove symlinks, submodules and invalid paths.')
    const [,mode,oid,bytes,name] = match
    if (name.split('/').some(part => /^(?:\.{0,2}|\.git|\.goverun|\.ssh|\.aws|\.docker|\.npmrc|\.netrc|\.pypirc|\.env(?:\..*)?|id_rsa|id_ed25519|.*\.(?:pem|key|p12|pfx))$/i.test(part) &&
         !/^\.env\.(example|sample|template)$/.test(part)))
      throw new Error('Refusing to upload a sensitive tracked path. Remove secrets from Git before deploying.')
    size += Number(bytes)
    return {oid,name,executable:mode==='100755',size:Number(bytes)}
  })
  if (!entries.some(e => e.name === 'Dockerfile')) throw new Error('Commit a Dockerfile at the root of your app.')
  if (size > limit*3/4) throw new Error('Use a smaller build context (16 MiB encoded).')
  const blobs = run('git',['cat-file','--batch'],'Cannot read the committed files.',true,entries.map(e=>e.oid+'\n').join(''))
  let offset = 0
  const source = entries.map(e => {
    const header = Buffer.from(e.oid+' blob '+e.size+'\n')
    if (!blobs.subarray(offset,offset+header.length).equals(header)) throw new Error('Invalid Git object.')
    offset += header.length
    const data = blobs.subarray(offset,offset+e.size)
    offset += e.size+1
    if (data.length !== e.size || blobs[offset-1] !== 10 || /-----BEGIN [^\n-]*PRIVATE KEY-----/.test(data.toString('latin1')))
      throw new Error('Unreadable file or private key in the build context.')
    return [e.name,e.executable,data.toString('base64')]
  })
  const body = Buffer.from(JSON.stringify({commit:ref,files:source}))
  if (body.length > limit) throw new Error('Use a smaller build context (16 MiB encoded).')
  return body
}

export function commitArtifact(project, repository) {
  const run = (cmd, args, message, binary=false, input) => {
    const result = spawnSync(cmd, args, {cwd:project, input, maxBuffer:limit, encoding:binary ? undefined:'utf8', timeout:30000,
      env:{PATH:process.env.PATH,HOME:process.env.HOME,DOCKER_CONFIG:process.env.DOCKER_CONFIG,
        GIT_OPTIONAL_LOCKS:'0',GIT_TERMINAL_PROMPT:'0',GIT_NO_REPLACE_OBJECTS:'1',GIT_NO_LAZY_FETCH:'1'}})
    if (result.status !== 0) throw new Error(message)
    return binary ? result.stdout : result.stdout.trim()
  }
  const git = (...args) => run('git', ['-c','core.fsmonitor=false',...args], 'Deploy from a Git checkout with a commit.')
  const ref = git('rev-parse','--verify','HEAD')
  if (!/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(ref) || git('status','--porcelain','--untracked-files=normal'))
    throw new Error('Commit or set aside local changes first. Company deployments use the image built for HEAD.')
  if (!repository) {
    const source = context(run,ref)
    if (git('rev-parse','--verify','HEAD') !== ref) throw new Error('The commit changed. Run goverun deploy again.')
    console.error('Source commit '+ref.slice(0,12))
    return {source}
  }
  const tag = repository + ':' + ref
  const output = run('docker', ['buildx','imagetools','inspect',tag,'--format','{{json .Manifest}}'],
    'Could not resolve '+tag+'. Check the CI build, your registry login and Docker Buildx.')
  let digest
  try { digest = JSON.parse(output).digest } catch {}
  if (typeof digest !== 'string' || !/^sha256:[a-f0-9]{64}$/.test(digest)) throw new Error('Expected an immutable image digest from the registry.')
  if (git('rev-parse','--verify','HEAD') !== ref) throw new Error('The commit changed. Run goverun deploy again.')
  console.error('Commit '+ref.slice(0,12)+' · '+digest)
  return {image:digest}
}
