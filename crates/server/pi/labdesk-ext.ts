// labdesk's extension for the pi coding agent (item 4-46). labdesk-pi loads it into every pi
// process it starts, with `-ne -e builtin:mcp -e <this file>`.
//
// - Registers the MCP servers labdesk gave the session (LABDESK_MCP, JSON), directly exposed.
// - Asks labdesk before every tool that is not read-only (default deny): the call waits on a
//   `confirm` dialog, which labdesk-pi turns into an ACP `session/request_permission`. labdesk
//   answers from its own rules (allowed folders, write guard, project approval policy), so the
//   rules stay in one place and are always current.
// - `/labdesk-readonly on|off` limits the tools to reading (reviewers, side chats).

import { homedir } from 'node:os'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const READ_ONLY = ['read', 'grep', 'find', 'ls']
// labdesk's own MCP tools (memory, wiki, guide) are labdesk's; it never asks itself.
const OWN = 'mcp__labdesk__'

// A tool path as pi's write and edit tools resolve it (pi 1.7.0 utils/paths.js normalizePath:
// unicode spaces, a leading @, Git Bash drive paths, ~ and file:// URLs). labdesk must check the
// file pi will really change, so this follows pi's rule step by step.
const UNICODE_SPACES = /[  -   　]/g
function piPath(cwd: string, input: string): string {
  let p = input.replace(UNICODE_SPACES, ' ')
  if (p.startsWith('@')) p = p.slice(1)
  if (process.platform === 'win32' && p.startsWith('/') && !p.startsWith('//') && !p.includes('\\')) {
    const m = p.match(/^\/(?:mnt\/|cygdrive\/)?([a-z])(?:\/(.*))?$/i)
    if (m) p = m[1].toUpperCase() + ':\\' + (m[2] ? m[2].replaceAll('/', '\\') : '')
  }
  if (p === '~') return homedir()
  if (p.startsWith('~/') || (process.platform === 'win32' && p.startsWith('~\\'))) return join(homedir(), p.slice(2))
  if (/^file:\/\//.test(p)) return fileURLToPath(p)
  return resolve(cwd, p)
}

export default function (pi: any) {
  let servers: Record<string, any> = {}
  try {
    servers = JSON.parse(process.env.LABDESK_MCP || '{}')
  } catch {
    servers = {}
  }
  for (const [name, config] of Object.entries(servers)) {
    try {
      pi.registerMcpServer(name, { ...config, exposure: 'direct' })
    } catch (e) {
      console.error('labdesk: MCP server ' + name + ' not registered: ' + e)
    }
  }

  let readOnly = false
  let before: string[] | null = null
  pi.registerCommand('labdesk-readonly', {
    description: 'labdesk: only reading tools (on) or all tools again (off)',
    handler: async (args: string) => {
      const on = String(args || '').trim() !== 'off'
      if (on && !readOnly) {
        before = pi.getActiveTools()
        pi.setActiveTools(READ_ONLY)
      } else if (!on && readOnly && before) {
        pi.setActiveTools(before)
      }
      readOnly = on
    },
  })

  pi.on('tool_call', async (event: any, ctx: any) => {
    const tool = String(event.toolName)
    if (READ_ONLY.includes(tool) || tool.startsWith(OWN)) return undefined
    if (readOnly) return { block: true, reason: 'labdesk: this session may only read files' }
    const input = event.input || {}
    const paths = ['path', 'file_path']
      .map((k) => input[k])
      .filter((p) => typeof p === 'string' && p)
      .map((p) => piPath(ctx.cwd, p))
    const ok = await ctx.ui.confirm(
      'labdesk-permission',
      JSON.stringify({ toolCallId: event.toolCallId, tool, input, paths, cwd: ctx.cwd }),
    )
    if (!ok) return { block: true, reason: 'labdesk did not allow this call (' + tool + ')' }
    return undefined
  })
}
