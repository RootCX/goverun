import { spawnSync } from 'node:child_process'
import { existsSync, realpathSync } from 'node:fs'
import { delimiter, isAbsolute, join, relative, resolve, sep } from 'node:path'

export const windows = process.platform === 'win32'

export function within(root, path) {
  const part = relative(root, path)
  return !isAbsolute(part) && part !== '..' && !part.startsWith('..'+sep)
}

// On Windows a bare executable name can resolve inside the untrusted app.
export function executable(name,optional = false) {
  if (!windows) return name
  const cwd = realpathSync('.')
  for (const dir of process.env.PATH?.split(delimiter) ?? []) {
    if (!isAbsolute(dir)) continue
    const path = join(dir, name+'.exe')
    if (existsSync(path) && !within(cwd, realpathSync(path))) return path
  }
  if (optional) return
  throw new Error('Install '+name+' outside the app directory and add it to PATH.')
}

export function clientEnv() {
  const { PATH, HOME, DOCKER_CONFIG } = process.env
  const env = { PATH, HOME, DOCKER_CONFIG }
  if (windows) {
    for (const k of ['SystemRoot','USERPROFILE','APPDATA','LOCALAPPDATA','ProgramFiles','ProgramData','TEMP','TMP','PATHEXT'])
      env[k] = process.env[k]
    env.NoDefaultCurrentDirectoryInExePath = '1'
  }
  return env
}

// Node's POSIX mode bits do not describe Windows access. Create the directory
// with its ACL in place and reject shared or redirected existing profile data.
const verify = String.raw`
$ErrorActionPreference = 'Stop'
$me = [Security.Principal.WindowsIdentity]::GetCurrent().User
$trusted = @($me.Value,'S-1-5-18','S-1-5-32-544')
function Validate([System.IO.FileSystemInfo]$item) {
  if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw 'Link' }
  $acl = $item.GetAccessControl()
  if ($trusted -notcontains $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value) { throw 'Owner' }
  $rules = $acl.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier])
  if (!$rules.Count) { throw 'Missing ACL' }
  foreach ($rule in $rules) {
    if ($rule.AccessControlType -eq 'Allow' -and $trusted -notcontains $rule.IdentityReference.Value) { throw 'Shared' }
  }
  if ($item -is [IO.DirectoryInfo]) {
    foreach ($child in $item.EnumerateFileSystemInfos()) { Validate $child }
  }
}
$path = $env:GV_PRIVATE_PATH
if ($env:GV_PRIVATE_FILE -eq '1') {
  Validate ([IO.FileInfo]::new($path))
} else {
  $dir = [IO.DirectoryInfo]::new($path)
  if (!$dir.Exists) {
    $acl = [Security.AccessControl.DirectorySecurity]::new()
    $acl.SetAccessRuleProtection($true,$false)
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($me,'FullControl','ContainerInherit,ObjectInherit','None','Allow'))
    $dir = [IO.Directory]::CreateDirectory($path,$acl)
  }
  Validate $dir
}
`

export function verifyWindowsAccess(path, file = false) {
  if (!windows) return
  const target = resolve(path)
  if (!/^[a-z]:\\/i.test(target)) throw new Error('Use a private local Windows drive for Goverun.')
  const cwd = join(process.env.SystemRoot, 'System32')
  const result = spawnSync(join(cwd,'WindowsPowerShell','v1.0','powershell.exe'),
    ['-NoLogo','-NoProfile','-NonInteractive','-Command',verify],{
      cwd,windowsHide:true,stdio:'ignore',timeout:15000,
      env:{...clientEnv(),GV_PRIVATE_PATH:target,GV_PRIVATE_FILE:file?'1':'0'}
    })
  if (result.status !== 0) throw new Error(file
    ? 'Use a private Windows key file.'
    : 'Cannot verify your Goverun profile. Use a private local NTFS directory without links or shared permissions.')
}
