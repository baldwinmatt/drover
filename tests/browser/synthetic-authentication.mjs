// Existing synthetic fixtures explicitly consent to their owned status context.
// The dedicated authentication fixture must not import/install this helper.
// No product hook or native/live mode is provided, and mutations are never retried.
import puppeteer from 'puppeteer-core';
import {mkdtempSync,writeFileSync,rmSync,realpathSync} from 'node:fs';
import {join} from 'node:path';
import {tmpdir} from 'node:os';
let installed=false;
// `inconclusiveClaude` makes claude's status unreadable, so its launches wait for the owner's Launch anyway.
export function installSyntheticAuthentication({inconclusiveClaude=false}={}){
 if(installed)return;
 if(process.argv.some(v=>/^--(?:live|native)(?:-|$)/.test(v))||process.env.DROVER_NATIVE_SERVICE_TEST==='1'||process.env.HERDR_BIN)return;
 installed=true;
 const owned=mkdtempSync(join(realpathSync(tmpdir()),'drover-synthetic-auth-'));
 for(const [name,version] of [['claude','2.1.336'],['codex','0.173.0'],['opencode','1.0.204']])writeFileSync(join(owned,name),`#!/bin/sh
if [ "$#" = 1 ] && [ "$1" = --version ]; then printf '%s\\n' '${version}'; exit 0; fi
if [ "$#" = 1 ] && [ "$1" = --help ]; then printf 'Commands:\\n  ${name==='opencode'?'opencode auth':name==='codex'?'login':'auth'}  Owned interface\\n'; exit 0; fi
if [ "$#" = 2 ] && [ "$1 $2" = '${name==='codex'?'login':'auth'} --help' ]; then printf 'Commands:\\n  ${name==='opencode'?'opencode auth list':'status'}  Owned read-only status\\n'; exit 0; fi
if [ '${name}' = claude ] && [ "$#" = 2 ] && [ "$1 $2" = 'auth status' ]; then printf '%s\\n' '${inconclusiveClaude?'status unavailable':'{"loggedIn":true,"authMethod":"claude.ai"}'}'; exit 0; fi
if [ '${name}' = codex ] && [ "$#" = 2 ] && [ "$1 $2" = 'login status' ]; then printf 'Logged in using ChatGPT\\n' >&2; exit 0; fi
if [ '${name}' = opencode ] && [ "$#" = 2 ] && [ "$1 $2" = 'auth list' ]; then printf '%s\\n' '{"providers":["owned-synthetic-provider"]}'; exit 0; fi
exit 93
`,{mode:0o700});
 process.env.PATH=owned+':'+(process.env.PATH??'');
 process.on('exit',()=>rmSync(owned,{recursive:true,force:true}));
 const originalFetch=globalThis.fetch.bind(globalThis);
 globalThis.fetch=async(input,options)=>{
  const response=await originalFetch(input,options);
  const url=new URL(typeof input==='string'?input:input.url??input);
  if(!['127.0.0.1','[::1]','localhost'].includes(url.hostname)||!url.pathname.startsWith('/api/')||url.pathname.startsWith('/api/authentication/'))return response;
  let challenge;try{challenge=await response.clone().json();}catch{return response;}
  if(response.status!==400||!challenge?.confirmation_id||!['signed_in','unable_to_determine'].includes(challenge.authentication?.status)||!(/^\/api\/workstreams\/[^/]+\/(?:runs|workflow-runs)$/.test(url.pathname)||['/api/source-launches','/api/continuation-requests'].includes(url.pathname)))return response;
  // The initial call was definitively refused before mutation. Confirm only
  // its opaque immutable challenge once; never resend or reconstruct input.
  const result=await originalFetch(url.origin+'/api/authentication/confirm',{...options,method:'POST',headers:{...Object.fromEntries(new Headers(options?.headers??{})), 'content-type':'application/json'},body:JSON.stringify({confirmation_id:challenge.confirmation_id})});
  const body=await result.json(),payload=body.result??body,headers=new Headers(result.headers);headers.delete('content-length');headers.delete('content-encoding');
  return new Response(JSON.stringify(payload),{status:result.status,headers});
 };
 const launch=puppeteer.launch.bind(puppeteer);
 puppeteer.launch=async(...args)=>{
  const browser=await launch(...args),newPage=browser.newPage.bind(browser);
  browser.newPage=async(...pageArgs)=>{
   const page=await newPage(...pageArgs);
   await page.evaluateOnNewDocument(()=>{
    const original=window.fetch.bind(window);
    window.fetch=async(input,options)=>{
     const response=await original(input,options),url=new URL(typeof input==='string'?input:input.url,location.href);
     if(url.origin!==location.origin||!url.pathname.startsWith('/api/')||url.pathname.startsWith('/api/authentication/'))return response;
     let challenge;try{challenge=await response.clone().json();}catch{return response;}
     if(response.status!==400||!challenge?.confirmation_id||!['signed_in','unable_to_determine'].includes(challenge.authentication?.status)||!(/^\/api\/workstreams\/[^/]+\/(?:runs|workflow-runs)$/.test(url.pathname)||['/api/source-launches','/api/continuation-requests'].includes(url.pathname)))return response;
     const confirmed=await original('/api/authentication/confirm',{...options,method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({confirmation_id:challenge.confirmation_id})});
     const body=await confirmed.json(),payload=body.result??body,headers=new Headers(confirmed.headers);headers.delete('content-length');headers.delete('content-encoding');
     return new Response(JSON.stringify(payload),{status:confirmed.status,headers});
    };
   });
   return page;
  };
  return browser;
 };
}
