#!/usr/bin/env node
// Tauri signCommand bridge: pass a single artifact path to sign-windows.ps1
// over stdin so spaces in product names cannot be mangled by PowerShell 5.1.
import { spawnSync } from 'node:child_process'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const target = process.argv[2]
if (!target) {
  console.error('[sign-one] missing artifact path')
  process.exit(1)
}

const script = path.join(path.dirname(fileURLToPath(import.meta.url)), 'sign-windows.ps1')
const result = spawnSync(
  'powershell',
  ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', script],
  { stdio: ['pipe', 'inherit', 'inherit'], input: `${target}\n`, env: process.env },
)
if (result.error) {
  console.error(`[sign-one] ${result.error.message}`)
  process.exit(1)
}
process.exit(result.status ?? 1)
