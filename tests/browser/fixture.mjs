// Shared setup for the synthetic browser tests: a free loopback port, an owned temp directory and executable stand-in tools.
import {readFileSync,mkdtempSync,realpathSync,writeFileSync,chmodSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import net from 'node:net';
export const freePort=()=>new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
export const tempDir=prefix=>mkdtempSync(join(realpathSync(tmpdir()),prefix));
// What the fake Herdr logged as typed into panes of session "demo".
export const herdrSends=log=>readFileSync(log,'utf8').split('\ndemo ').filter(l=>/^(pane send-text|agent send-keys) /.test(l)).map(l=>l.trimEnd());
export const writeExecutable=(path,text,mode=0o755)=>{writeFileSync(path,text,{mode});chmodSync(path,mode);return path;};
// A Claude stand-in that answers only the owned version, help and authentication-status probes.
export const FAKE_CLAUDE=`#!/bin/sh
if [ "$#" = 1 ] && [ "$1" = --version ]; then printf '2.1.336\\n'; exit 0; fi
if [ "$#" = 1 ] && [ "$1" = --help ]; then printf 'Commands:\\n  auth  Owned interface\\n'; exit 0; fi
if [ "$#" = 2 ] && [ "$1 $2" = 'auth --help' ]; then printf 'Commands:\\n  status  Owned status\\n'; exit 0; fi
if [ "$#" = 2 ] && [ "$1 $2" = 'auth status' ]; then printf '%s\\n' '{"loggedIn":true,"authMethod":"claude.ai"}'; exit 0; fi
exit 93
`;
// The same stub with an unreadable auth status: launches wait for the owner's Launch anyway.
export const FAKE_CLAUDE_INCONCLUSIVE=FAKE_CLAUDE.replace(`'{"loggedIn":true,"authMethod":"claude.ai"}'`,`'status unavailable'`);
