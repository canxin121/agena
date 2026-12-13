//! Static directory file serving for L1 capability-token preview leases (`/_preview/{token}/...`).
use std::path::{Component, Path, PathBuf};

use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header},
    response::Response,
};
use bytes::Bytes;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use super::static_lease::{PreviewPathLease, is_sensitive_segment};
use crate::{ApiResult, AppError};

const MAX_SHIM_HTML_BYTES: u64 = 8 * 1024 * 1024;
const STREAM_CHUNK_BYTES: usize = 64 * 1024;

const STORAGE_SHIM_SCRIPT: &str = concat!(
    "<script>(function(){",
    "function m(){var s=Object.create(null);return{",
    "getItem:function(k){k=String(k);return Object.prototype.hasOwnProperty.call(s,k)?s[k]:null;},",
    "setItem:function(k,v){s[String(k)]=String(v);},",
    "removeItem:function(k){delete s[String(k)];},",
    "clear:function(){s=Object.create(null);},",
    "key:function(i){var ks=Object.keys(s);return i>=0&&i<ks.length?ks[i]:null;},",
    "get length(){return Object.keys(s).length;}",
    "};}",
    "['localStorage','sessionStorage'].forEach(function(n){",
    "try{var st=window[n];if(!st)throw 0;var p='__agena_p__';st.setItem(p,'1');st.removeItem(p);}catch(_){",
    "try{Object.defineProperty(window,n,{configurable:true,enumerable:true,value:m()});}catch(__){}",
    "}",
    "});",
    "try{void navigator.serviceWorker;}catch(_){try{var sw={controller:null,ready:new Promise(function(){}),register:function(){return Promise.resolve({installing:null,waiting:null,active:null,scope:'/',updateViaCache:'imports',update:function(){return Promise.resolve();},unregister:function(){return Promise.resolve(false);},addEventListener:function(){},removeEventListener:function(){}});},getRegistration:function(){return Promise.resolve(undefined);},getRegistrations:function(){return Promise.resolve([]);},addEventListener:function(){},removeEventListener:function(){},startMessages:function(){}};Object.defineProperty(navigator,'serviceWorker',{configurable:true,enumerable:true,get:function(){return sw;}});}catch(__){}}",
    "if(typeof window.origin==='string'&&window.origin==='null'){try{var dc={match:function(){return Promise.resolve(undefined);},matchAll:function(){return Promise.resolve([]);},add:function(){return Promise.resolve();},addAll:function(){return Promise.resolve();},put:function(){return Promise.resolve();},delete:function(){return Promise.resolve(false);},keys:function(){return Promise.resolve([]);}};var cs={open:function(){return Promise.resolve(dc);},match:function(){return Promise.resolve(undefined);},has:function(){return Promise.resolve(false);},delete:function(){return Promise.resolve(false);},keys:function(){return Promise.resolve([]);}};Object.defineProperty(window,'caches',{configurable:true,enumerable:true,value:cs});}catch(_){}}",
    "})();</script>"
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MimeSpec {
    content_type: &'static str,
    is_sandboxed_doc: bool,
    is_html: bool,
}

fn mime_for_path(path: &Path) -> Option<MimeSpec> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let spec = match ext.as_str() {
        "html" | "htm" => MimeSpec {
            content_type: "text/html; charset=utf-8",
            is_sandboxed_doc: true,
            is_html: true,
        },
        "xhtml" => MimeSpec {
            content_type: "application/xhtml+xml; charset=utf-8",
            is_sandboxed_doc: true,
            is_html: false,
        },
        "svg" => MimeSpec {
            content_type: "image/svg+xml",
            is_sandboxed_doc: true,
            is_html: false,
        },
        "css" => MimeSpec {
            content_type: "text/css; charset=utf-8",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "js" | "mjs" => MimeSpec {
            content_type: "text/javascript; charset=utf-8",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "json" | "map" => MimeSpec {
            content_type: "application/json; charset=utf-8",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "png" => MimeSpec {
            content_type: "image/png",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "jpg" | "jpeg" => MimeSpec {
            content_type: "image/jpeg",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "gif" => MimeSpec {
            content_type: "image/gif",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "webp" => MimeSpec {
            content_type: "image/webp",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "avif" => MimeSpec {
            content_type: "image/avif",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "ico" => MimeSpec {
            content_type: "image/x-icon",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "woff" => MimeSpec {
            content_type: "font/woff",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "woff2" => MimeSpec {
            content_type: "font/woff2",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "ttf" => MimeSpec {
            content_type: "font/ttf",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "otf" => MimeSpec {
            content_type: "font/otf",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "wasm" => MimeSpec {
            content_type: "application/wasm",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "mp3" => MimeSpec {
            content_type: "audio/mpeg",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "wav" => MimeSpec {
            content_type: "audio/wav",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "ogg" => MimeSpec {
            content_type: "audio/ogg",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "mp4" => MimeSpec {
            content_type: "video/mp4",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "webm" => MimeSpec {
            content_type: "video/webm",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "txt" => MimeSpec {
            content_type: "text/plain; charset=utf-8",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "xml" => MimeSpec {
            content_type: "application/xml; charset=utf-8",
            is_sandboxed_doc: false,
            is_html: false,
        },
        "webmanifest" => MimeSpec {
            content_type: "application/manifest+json; charset=utf-8",
            is_sandboxed_doc: false,
            is_html: false,
        },
        _ => return None,
    };
    Some(spec)
}

pub(crate) fn inject_storage_shim(html: &str) -> String {
    inject_head_script(html, STORAGE_SHIM_SCRIPT)
}

const PROXY_RUNTIME_SHIM_BODY: &str = r#"function(B,T){
function makeStore(){var s=Object.create(null);return{getItem:function(k){k=String(k);return Object.prototype.hasOwnProperty.call(s,k)?s[k]:null;},setItem:function(k,v){s[String(k)]=String(v);},removeItem:function(k){delete s[String(k)];},clear:function(){s=Object.create(null);},key:function(i){var ks=Object.keys(s);return i>=0&&i<ks.length?ks[i]:null;},get length(){return Object.keys(s).length;}};}
['localStorage','sessionStorage'].forEach(function(n){try{var st=window[n];if(!st)throw 0;var p='__agena_p__';st.setItem(p,'1');st.removeItem(p);}catch(_){try{Object.defineProperty(window,n,{configurable:true,enumerable:true,value:makeStore()});}catch(__){}}});
try{void document.cookie;}catch(_){var ck=Object.create(null);try{Object.defineProperty(document,'cookie',{configurable:true,enumerable:true,get:function(){return Object.keys(ck).map(function(k){return k+'='+ck[k];}).join('; ');},set:function(v){var s=String(v||''),semi=s.indexOf(';'),pair=(semi>=0?s.slice(0,semi):s),eq=pair.indexOf('=');if(eq>0){var nm=pair.slice(0,eq).trim(),vl=pair.slice(eq+1).trim();if(/;\s*max-age\s*=\s*-?0\b/i.test(s))delete ck[nm];else if(nm)ck[nm]=vl;}}});}catch(__){}}
try{void navigator.serviceWorker;}catch(_){try{var swNoop={controller:null,ready:new Promise(function(){}),register:function(){return Promise.resolve({installing:null,waiting:null,active:null,scope:B,updateViaCache:'imports',update:function(){return Promise.resolve();},unregister:function(){return Promise.resolve(false);},addEventListener:function(){},removeEventListener:function(){}});},getRegistration:function(){return Promise.resolve(undefined);},getRegistrations:function(){return Promise.resolve([]);},addEventListener:function(){},removeEventListener:function(){},startMessages:function(){}};Object.defineProperty(navigator,'serviceWorker',{configurable:true,enumerable:true,get:function(){return swNoop;}});}catch(__){}}
if(typeof window.origin==='string'&&window.origin==='null'){try{var dummyCache={match:function(){return Promise.resolve(undefined);},matchAll:function(){return Promise.resolve([]);},add:function(){return Promise.resolve();},addAll:function(){return Promise.resolve();},put:function(){return Promise.resolve();},delete:function(){return Promise.resolve(false);},keys:function(){return Promise.resolve([]);}};var dummyCaches={open:function(){return Promise.resolve(dummyCache);},match:function(){return Promise.resolve(undefined);},has:function(){return Promise.resolve(false);},delete:function(){return Promise.resolve(false);},keys:function(){return Promise.resolve([]);}};Object.defineProperty(window,'caches',{configurable:true,enumerable:true,value:dummyCaches});}catch(_){}}
var L=null,C=null;try{L=new URL(T);}catch(_){}try{C=new URL(location.href);}catch(_){}
var LB=(L&&L.pathname&&L.pathname!=='/')?L.pathname.replace(/\/+$/,''):'';
var bNoSlash=B.slice(0,-1);
function isLoop(h){h=String(h||'').toLowerCase().replace(/\.$/,'');return h==='localhost'||h==='ip6-localhost'||h==='127.0.0.1'||h==='0.0.0.0'||h==='[::1]'||h==='::1'||h==='[::]'||h==='::';}
function sameUp(u){if(!L)return false;var lp=L.port||(L.protocol==='https:'?'443':'80');var up=u.port||(u.protocol==='https:'||u.protocol==='wss:'?'443':'80');if(lp!==up)return false;var uh=u.hostname.toLowerCase().replace(/\.$/,''),lh=L.hostname.toLowerCase().replace(/\.$/,'');if(uh===lh)return true;if(isLoop(uh)&&isLoop(lh))return true;if(isLoop(lh)&&C&&uh===C.hostname.toLowerCase().replace(/\.$/,''))return true;return false;}
function stripBase(pathname){var p=String(pathname||'');if(LB){if(p===LB)return '';if(p.indexOf(LB+'/')===0)return p.slice(LB.length+1).replace(/^\/+/,'');}return p.replace(/^\/+/,'');}
function wsOrigin(){var p=(C&&C.protocol==='https:')||location.protocol==='https:'?'wss:':'ws:';return p+'//'+(C?C.host:location.host);}
function httpOrigin(){return C?(C.protocol+'//'+C.host):(location.protocol+'//'+location.host);}
function skipScheme(s){return s[0]==='#'||/^(?:data|blob|javascript|mailto|tel|about):/i.test(s);}
function rw(raw,isWs){if(typeof raw!=='string'||!raw||skipScheme(raw))return raw;
if(raw.indexOf(B)===0||raw===bNoSlash||raw.indexOf(bNoSlash+'?')===0||raw.indexOf(bNoSlash+'#')===0){var n0=raw===bNoSlash?B:(raw.indexOf(B)===0?raw:(B+raw.slice(bNoSlash.length)));return isWs?wsOrigin()+n0:n0;}
if(raw[0]==='/'&&raw[1]!=='/'){var t0=raw.indexOf('/_preview/')===0?raw.slice(10):stripBase(raw);return isWs?wsOrigin()+B+t0:B+t0;}
try{var baseUri=(typeof document!=='undefined'&&document.baseURI&&/^https?:/i.test(document.baseURI))?document.baseURI:location.href;
var u=new URL(raw,baseUri);
var wantWs=Boolean(isWs||u.protocol==='ws:'||u.protocol==='wss:');
if(C&&u.host===C.host&&(u.protocol===C.protocol||u.protocol==='ws:'||u.protocol==='wss:')){if(u.pathname.indexOf(B)===0||u.pathname===bNoSlash){var pOk=(u.pathname===bNoSlash?B:u.pathname)+u.search+u.hash;return wantWs?wsOrigin()+pOk:(u.pathname===bNoSlash?httpOrigin()+pOk:raw);}var pEsc=u.pathname.indexOf('/_preview/')===0?u.pathname.slice(10):stripBase(u.pathname);var tEsc=pEsc+u.search+u.hash;return wantWs?wsOrigin()+B+tEsc:B+tEsc;}
if((u.protocol==='http:'||u.protocol==='https:'||u.protocol==='ws:'||u.protocol==='wss:')&&sameUp(u)){var tUp=stripBase(u.pathname)+u.search+u.hash;return wantWs?wsOrigin()+B+tUp:B+tUp;}}catch(_){}
return raw;}
function isProxiedUrl(s){if(typeof s!=='string'||!s)return false;if(s.indexOf(B)===0||s===bNoSlash)return true;try{var u=new URL(s,location.href);return Boolean(C&&u.host===C.host&&(u.pathname.indexOf(B)===0||u.pathname===bNoSlash));}catch(_){return false;}}
function rwSrcset(v){if(typeof v!=='string'||!v)return v;return v.replace(/(^|,\s*)(\S+)/g,function(m,lead,urlTok){var trail='';if(urlTok.slice(-1)===','){trail=',';urlTok=urlTok.slice(0,-1);}return lead+rw(urlTok,false)+trail;});}
function rwCss(css){if(typeof css!=='string'||!css)return css;return css.replace(/url\(\s*("([^"]+)"|'([^']+)'|([^"')\s][^)\s]*))\s*\)/gi,function(m,all,dq,sq,bare){var v=dq||sq||bare||'';var nv=rw(v,false);if(nv===v)return m;var q=dq?'"':(sq?"'":'');return 'url('+q+nv+q+')';}).replace(/(@import\s+)("([^"]+)"|'([^']+)')/gi,function(m,pre,all,dq,sq){var v=dq||sq||'';var nv=rw(v,false);if(nv===v)return m;var q=dq?'"':"'";return pre+q+nv+q;});}
function normHeaders(h){if(!h||typeof Headers==='undefined')return h;try{var nh=new Headers(h);var auth=nh.get('authorization');if(auth&&!nh.has('x-agena-preview-authorization'))nh.set('x-agena-preview-authorization',auth);return nh;}catch(_){return h;}}
function isStreamBody(b){return typeof ReadableStream!=='undefined'&&b instanceof ReadableStream;}
function normInit(urlStr,init,reqObj,bodyOverride){if(!isProxiedUrl(urlStr))return init;var out={};if(reqObj){out.method=reqObj.method;out.headers=normHeaders(reqObj.headers);out.mode=reqObj.mode==='same-origin'?'cors':reqObj.mode;out.credentials=reqObj.credentials==='include'?'omit':reqObj.credentials;out.cache=reqObj.cache;out.redirect=reqObj.redirect;out.integrity=reqObj.integrity;out.keepalive=reqObj.keepalive;out.signal=reqObj.signal;}if(init&&typeof init==='object'){for(var k in init){if(Object.prototype.hasOwnProperty.call(init,k))out[k]=init[k];}}else if(!reqObj&&bodyOverride===undefined){return init;}if(bodyOverride!==undefined&&bodyOverride!==null)out.body=bodyOverride;if(out.mode==='same-origin')out.mode='cors';if(out.credentials==='include')out.credentials='omit';if(out.headers!==undefined)out.headers=normHeaders(out.headers);if(isStreamBody(out.body)&&out.duplex===undefined)out.duplex='half';return out;}
if(typeof window.Request==='function'){var OReq=window.Request;function PReq(input,init){if(typeof input==='string'){var u1=rw(input,false);var i1=normInit(u1,init,null,undefined);return i1!==undefined?new OReq(u1,i1):new OReq(u1);}if(typeof URL!=='undefined'&&input instanceof URL){var u2=rw(input.href,false);var i2=normInit(u2,init,null,undefined);return i2!==undefined?new OReq(u2,i2):new OReq(u2);}if(input instanceof OReq){var u3=rw(input.url,false);if(u3===input.url&&isProxiedUrl(u3)){var iSame=normInit(u3,init,null,undefined);return iSame!==undefined?new OReq(input,iSame):new OReq(input);}if(u3!==input.url&&((init&&init.body!==undefined)||input.method==='GET'||input.method==='HEAD'||input.body===null)){try{return new OReq(u3,normInit(u3,init,input,undefined));}catch(_){}}}return init!==undefined?new OReq(input,init):new OReq(input);}PReq.prototype=OReq.prototype;window.Request=PReq;}
if(typeof window.fetch==='function'){var of=window.fetch;window.fetch=function(input,init){try{if(typeof input==='string'){var u1=rw(input,false);return of.call(this,u1,normInit(u1,init,null,undefined));}if(typeof URL!=='undefined'&&input instanceof URL){var u2=rw(input.href,false);return of.call(this,u2,normInit(u2,init,null,undefined));}if(input&&typeof input.url==='string'){var u3=rw(input.url,false);if(u3!==input.url){if((!init||init.body===undefined)&&input.method&&input.method!=='GET'&&input.method!=='HEAD'&&input.body!==null&&typeof input.arrayBuffer==='function'&&!input.bodyUsed){var self=this,bp=typeof input.clone==='function'?input.clone().arrayBuffer():input.arrayBuffer();return bp.then(function(buf){return of.call(self,u3,normInit(u3,init,input,buf));});}return of.call(this,u3,normInit(u3,init,input,undefined));}if(isProxiedUrl(u3)){if(init){return of.call(this,input,normInit(u3,init,null,undefined));}if(input.mode==='same-origin'||input.credentials==='include'||(input.headers&&typeof input.headers.get==='function'&&input.headers.get('authorization')&&!input.headers.has('x-agena-preview-authorization'))){return of.call(this,input,normInit(u3,{mode:input.mode,credentials:input.credentials,headers:input.headers},null,undefined));}}}}catch(_){}return of.call(this,input,init);};}
if(typeof XMLHttpRequest==='function'){var oo=XMLHttpRequest.prototype.open,osh=XMLHttpRequest.prototype.setRequestHeader,osd=XMLHttpRequest.prototype.send;XMLHttpRequest.prototype.open=function(method,url){var args=Array.prototype.slice.call(arguments);var nu=typeof url==='string'?rw(url,false):((typeof URL!=='undefined'&&url instanceof URL)?rw(url.href,false):url);args[1]=nu;this.__agenaProxied=typeof nu==='string'&&isProxiedUrl(nu);return oo.apply(this,args);};XMLHttpRequest.prototype.setRequestHeader=function(name,value){if(this.__agenaProxied&&String(name||'').toLowerCase()==='authorization'){try{osh.call(this,'X-Agena-Preview-Authorization',value);}catch(_){}}return osh.apply(this,arguments);};XMLHttpRequest.prototype.send=function(){if(this.__agenaProxied&&this.withCredentials){try{this.withCredentials=false;}catch(_){}}return osd.apply(this,arguments);};}
if(typeof window.WebSocket==='function'){var OWS=window.WebSocket;function PWS(url,protocols){var u=typeof url==='string'?rw(url,true):((typeof URL!=='undefined'&&url instanceof URL)?rw(url.href,true):url);return protocols!==undefined?new OWS(u,protocols):new OWS(u);}PWS.prototype=OWS.prototype;PWS.CONNECTING=OWS.CONNECTING;PWS.OPEN=OWS.OPEN;PWS.CLOSING=OWS.CLOSING;PWS.CLOSED=OWS.CLOSED;window.WebSocket=PWS;}
if(typeof window.EventSource==='function'){var OES=window.EventSource;function PES(url,cfg){var u=typeof url==='string'?rw(url,false):((typeof URL!=='undefined'&&url instanceof URL)?rw(url.href,false):url);if(typeof u==='string'&&isProxiedUrl(u)&&cfg&&cfg.withCredentials){cfg={withCredentials:false};}return cfg!==undefined?new OES(u,cfg):new OES(u);}PES.prototype=OES.prototype;PES.CONNECTING=OES.CONNECTING;PES.OPEN=OES.OPEN;PES.CLOSED=OES.CLOSED;window.EventSource=PES;}
if(typeof Navigator!=='undefined'&&Navigator.prototype&&typeof Navigator.prototype.sendBeacon==='function'){var osb=Navigator.prototype.sendBeacon;Navigator.prototype.sendBeacon=function(url,data){var u=typeof url==='string'?rw(url,false):((typeof URL!=='undefined'&&url instanceof URL)?rw(url.href,false):url);return osb.call(this,u,data);};}
if(typeof window.open==='function'){var oop=window.open;window.open=function(url){var args=Array.prototype.slice.call(arguments);if(typeof url==='string')args[0]=rw(url,false);else if(typeof URL!=='undefined'&&url instanceof URL)args[0]=rw(url.href,false);return oop.apply(this,args);};}
function mkWorkerPre(abs){return '(function(ABS,HO,WO,B,T){var L=null,A=null;try{L=new URL(T);}catch(_){}try{A=new URL(ABS);}catch(_){}var LB=(L&&L.pathname&&L.pathname!=="/")?L.pathname.replace(/\\/+$/,""):"",bNo=B.slice(0,-1);function isLoop(h){h=String(h||"").toLowerCase().replace(/\\.$/,"");return h==="localhost"||h==="ip6-localhost"||h==="127.0.0.1"||h==="0.0.0.0"||h==="[::1]"||h==="::1"||h==="[::]"||h==="::";}function sameUp(u){if(!L)return false;var lp=L.port||(L.protocol==="https:"?"443":"80"),up=u.port||(u.protocol==="https:"||u.protocol==="wss:"?"443":"80");if(lp!==up)return false;var uh=u.hostname.toLowerCase().replace(/\\.$/,""),lh=L.hostname.toLowerCase().replace(/\\.$/,"");return uh===lh||(isLoop(uh)&&isLoop(lh))||Boolean(isLoop(lh)&&A&&uh===A.hostname.toLowerCase().replace(/\\.$/,""));}function stripB(p){p=String(p||"");if(LB){if(p===LB)return "";if(p.indexOf(LB+"/")===0)return p.slice(LB.length+1).replace(/^\\/+/, "");}return p.replace(/^\\/+/, "");}function rw(raw,isWs){if(typeof raw!=="string"||!raw||/^(?:data|blob|javascript):/i.test(raw))return raw;if(raw.indexOf(B)===0||raw===bNo)return (isWs?WO:HO)+(raw===bNo?B:raw);if(raw[0]==="/"&&raw[1]!=="/"){var t0=raw.indexOf("/_preview/")===0?raw.slice(10):stripB(raw);return (isWs?WO:HO)+B+t0;}try{var u=new URL(raw,ABS),w=Boolean(isWs||u.protocol==="ws:"||u.protocol==="wss:");if(A&&u.host===A.host&&(u.protocol===A.protocol||u.protocol==="ws:"||u.protocol==="wss:")){if(u.pathname.indexOf(B)===0||u.pathname===bNo)return (w?WO:HO)+(u.pathname===bNo?B:u.pathname)+u.search+u.hash;var pe=u.pathname.indexOf("/_preview/")===0?u.pathname.slice(10):stripB(u.pathname);return (w?WO:HO)+B+pe+u.search+u.hash;}if((u.protocol==="http:"||u.protocol==="https:"||u.protocol==="ws:"||u.protocol==="wss:")&&sameUp(u))return (w?WO:HO)+B+stripB(u.pathname)+u.search+u.hash;}catch(_){}return raw;}function isP(s){return typeof s==="string"&&s.indexOf(HO+B)===0;}function nH(h){if(!h||typeof Headers==="undefined")return h;try{var nh=new Headers(h),a=nh.get("authorization");if(a&&!nh.has("x-agena-preview-authorization"))nh.set("x-agena-preview-authorization",a);return nh;}catch(_){return h;}}function nI(u,init,rq,bo){if(!isP(u))return init;var o={};if(rq){o.method=rq.method;o.headers=nH(rq.headers);o.mode=rq.mode==="same-origin"?"cors":rq.mode;o.credentials=rq.credentials==="include"?"omit":rq.credentials;o.cache=rq.cache;o.redirect=rq.redirect;o.integrity=rq.integrity;o.keepalive=rq.keepalive;o.signal=rq.signal;}if(init&&typeof init==="object"){for(var k in init){if(Object.prototype.hasOwnProperty.call(init,k))o[k]=init[k];}}else if(!rq&&bo===undefined){return init;}if(bo!==undefined&&bo!==null)o.body=bo;if(o.mode==="same-origin")o.mode="cors";if(o.credentials==="include")o.credentials="omit";if(o.headers!==undefined)o.headers=nH(o.headers);return o;}if(typeof self.Request==="function"){var OR=self.Request;function PR(i,init){if(typeof i==="string"){var u1=rw(i,false),i1=nI(u1,init,null,undefined);return i1!==undefined?new OR(u1,i1):new OR(u1);}if(typeof URL!=="undefined"&&i instanceof URL){var u2=rw(i.href,false),i2=nI(u2,init,null,undefined);return i2!==undefined?new OR(u2,i2):new OR(u2);}return init!==undefined?new OR(i,init):new OR(i);}PR.prototype=OR.prototype;self.Request=PR;}if(typeof self.fetch==="function"){var of=self.fetch;self.fetch=function(i,init){if(typeof i==="string"){var u=rw(i,false);return of.call(this,u,nI(u,init,null,undefined));}if(typeof URL!=="undefined"&&i instanceof URL){var u2=rw(i.href,false);return of.call(this,u2,nI(u2,init,null,undefined));}if(i&&typeof i.url==="string"){var u3=rw(i.url,false);if(u3!==i.url){if((!init||init.body===undefined)&&i.method&&i.method!=="GET"&&i.method!=="HEAD"&&i.body!==null&&typeof i.arrayBuffer==="function"&&!i.bodyUsed){var s=this,bp=typeof i.clone==="function"?i.clone().arrayBuffer():i.arrayBuffer();return bp.then(function(b){return of.call(s,u3,nI(u3,init,i,b));});}return of.call(this,u3,nI(u3,init,i,undefined));}if(isP(u3)&&init)return of.call(this,i,nI(u3,init,null,undefined));}return of.call(this,i,init);};}if(typeof self.importScripts==="function"){var ois=self.importScripts;self.importScripts=function(){var a=[];for(var i=0;i<arguments.length;i++)a.push(typeof arguments[i]==="string"?rw(arguments[i],false):arguments[i]);return ois.apply(this,a);};}if(typeof self.WebSocket==="function"){var OWS=self.WebSocket;function PWS(u,p){var nu=typeof u==="string"?rw(u,true):(u instanceof URL?rw(u.href,true):u);return p!==undefined?new OWS(nu,p):new OWS(nu);}PWS.prototype=OWS.prototype;self.WebSocket=PWS;}if(typeof self.XMLHttpRequest==="function"){var oo=self.XMLHttpRequest.prototype.open,osh=self.XMLHttpRequest.prototype.setRequestHeader,osd=self.XMLHttpRequest.prototype.send;self.XMLHttpRequest.prototype.open=function(m,u){var a=Array.prototype.slice.call(arguments),nu=typeof u==="string"?rw(u,false):(u instanceof URL?rw(u.href,false):u);a[1]=nu;this.__ap=isP(nu);return oo.apply(this,a);};self.XMLHttpRequest.prototype.setRequestHeader=function(n,v){if(this.__ap&&String(n||"").toLowerCase()==="authorization"){try{osh.call(this,"X-Agena-Preview-Authorization",v);}catch(_){}}return osh.apply(this,arguments);};self.XMLHttpRequest.prototype.send=function(){if(this.__ap&&this.withCredentials){try{this.withCredentials=false;}catch(_){}}return osd.apply(this,arguments);};}})('+JSON.stringify(abs)+','+JSON.stringify(httpOrigin())+','+JSON.stringify(wsOrigin())+','+JSON.stringify(B)+','+JSON.stringify(T)+');';}
if(typeof window.Worker==='function'&&typeof Blob==='function'&&typeof URL!=='undefined'&&typeof URL.createObjectURL==='function'){var OW=window.Worker;function PW(scriptURL,options){var raw=typeof scriptURL==='string'?scriptURL:(scriptURL instanceof URL?scriptURL.href:String(scriptURL));var nu=rw(raw,false);if(isProxiedUrl(nu)){try{var abs=nu.indexOf('http')===0?nu:(httpOrigin()+(nu[0]==='/'?nu:'/'+nu));var isMod=Boolean(options&&options.type==='module');var pre=mkWorkerPre(abs);var code=pre+(isMod?('var __aq=[];function __ab(e){e.stopImmediatePropagation();__aq.push(e);}self.addEventListener("message",__ab);import('+JSON.stringify(abs)+').then(function(){self.removeEventListener("message",__ab);for(var i=0;i<__aq.length;i++){var m=__aq[i];self.dispatchEvent(new MessageEvent("message",{data:m.data,origin:m.origin,lastEventId:m.lastEventId,source:m.source,ports:m.ports}));}__aq.length=0;},function(err){self.removeEventListener("message",__ab);setTimeout(function(){throw err;},0);});'):('importScripts('+JSON.stringify(abs)+');'));var blobUrl=URL.createObjectURL(new Blob([code],{type:'text/javascript'}));if(isMod){var wOpts={};for(var wk in options){if(Object.prototype.hasOwnProperty.call(options,wk)&&wk!=='type')wOpts[wk]=options[wk];}return new OW(blobUrl,wOpts);}return options!==undefined?new OW(blobUrl,options):new OW(blobUrl);}catch(_){}}return options!==undefined?new OW(nu,options):new OW(nu);}PW.prototype=OW.prototype;window.Worker=PW;}
var URL_ATTRS={src:1,href:1,action:1,formaction:1,poster:1,'hx-get':1,'hx-post':1,'hx-put':1,'hx-patch':1,'hx-delete':1};
var osa=(typeof Element!=='undefined'&&Element.prototype&&typeof Element.prototype.setAttribute==='function')?Element.prototype.setAttribute:null;
if(osa){Element.prototype.setAttribute=function(name,value){var low=String(name||'').toLowerCase();if(typeof value==='string'){if(URL_ATTRS[low]){value=rw(value,false);}else if(low==='srcset'){value=rwSrcset(value);}else if(low==='crossorigin'&&value.toLowerCase()==='use-credentials'){value='anonymous';}}return osa.call(this,name,value);};}
function hookProp(ctor,prop,isSet){if(!ctor||!ctor.prototype)return;try{var d=Object.getOwnPropertyDescriptor(ctor.prototype,prop);if(d&&typeof d.set==='function'){Object.defineProperty(ctor.prototype,prop,{configurable:true,enumerable:d.enumerable,get:d.get,set:function(v){return d.set.call(this,typeof v==='string'?(isSet?rwSrcset(v):rw(v,false)):v);}});}}catch(_){}}
if(typeof window!=='undefined'){hookProp(window.HTMLScriptElement,'src',false);hookProp(window.HTMLLinkElement,'href',false);hookProp(window.HTMLImageElement,'src',false);hookProp(window.HTMLImageElement,'srcset',true);hookProp(window.HTMLAnchorElement,'href',false);hookProp(window.HTMLAreaElement,'href',false);hookProp(window.HTMLFormElement,'action',false);hookProp(window.HTMLButtonElement,'formAction',false);hookProp(window.HTMLInputElement,'formAction',false);hookProp(window.HTMLMediaElement,'src',false);hookProp(window.HTMLVideoElement,'poster',false);hookProp(window.HTMLSourceElement,'src',false);hookProp(window.HTMLSourceElement,'srcset',true);hookProp(window.HTMLIframeElement,'src',false);hookProp(window.HTMLEmbedElement,'src',false);hookProp(window.HTMLObjectElement,'data',false);}
var ATTR_LIST=['src','href','action','formaction','poster','hx-get','hx-post','hx-put','hx-patch','hx-delete'];
var ATTR_SEL='[src],[href],[action],[formaction],[poster],[hx-get],[hx-post],[hx-put],[hx-patch],[hx-delete],[srcset],[crossorigin],style';
function fixNode(node){if(!node||node.nodeType!==1||!osa)return;for(var i=0;i<ATTR_LIST.length;i++){var a=ATTR_LIST[i],v=node.getAttribute&&node.getAttribute(a);if(v){var nv=rw(v,false);if(nv!==v)osa.call(node,a,nv);}}var ss=node.getAttribute&&node.getAttribute('srcset');if(ss){var nss=rwSrcset(ss);if(nss!==ss)osa.call(node,'srcset',nss);}var co=node.getAttribute&&node.getAttribute('crossorigin');if(co&&co.toLowerCase()==='use-credentials'){osa.call(node,'crossorigin','anonymous');}if(node.tagName==='STYLE'&&node.textContent){var nc=rwCss(node.textContent);if(nc!==node.textContent)node.textContent=nc;}if(node.querySelectorAll){var list=node.querySelectorAll(ATTR_SEL);for(var j=0;j<list.length;j++)fixNode(list[j]);}}
if(typeof MutationObserver==='function'&&typeof document!=='undefined'){try{var mo=new MutationObserver(function(muts){for(var i=0;i<muts.length;i++){var added=muts[i].addedNodes;for(var j=0;j<added.length;j++)fixNode(added[j]);}});var startMo=function(){if(document.documentElement)mo.observe(document.documentElement,{childList:true,subtree:true});};if(document.documentElement)startMo();else document.addEventListener('DOMContentLoaded',startMo,{once:true});}catch(_){}}
if(typeof window.addEventListener==='function'&&osa){window.addEventListener('click',function(e){if(e.defaultPrevented)return;var el=e.target&&e.target.closest?e.target.closest('a[href],area[href]'):null;if(!el)return;var hv=el.getAttribute('href');if(hv){var nh=rw(hv,false);if(nh!==hv)osa.call(el,'href',nh);}},false);window.addEventListener('submit',function(e){if(e.defaultPrevented)return;var fm=e.target;if(fm&&fm.getAttribute){var av=fm.getAttribute('action');if(av){var na=rw(av,false);if(na!==av)osa.call(fm,'action',na);}}var sb=e.submitter;if(sb&&sb.getAttribute){var fav=sb.getAttribute('formaction');if(fav){var nfa=rw(fav,false);if(nfa!==fav)osa.call(sb,'formaction',nfa);}}},false);}
if(window.history){['pushState','replaceState'].forEach(function(fn){var orig=window.history[fn];if(typeof orig==='function'){window.history[fn]=function(){try{return orig.apply(this,arguments);}catch(_){}};}});}
}"#;

pub(crate) fn inject_proxy_runtime_shim(
    html: &str,
    proxy_base_path: &str,
    target_origin: &str,
) -> String {
    if html.contains("data-agena-proxy-shim") {
        return html.to_owned();
    }
    let base_json = serde_json::to_string(proxy_base_path).unwrap_or_else(|_| "\"/\"".to_owned());
    let target_json = serde_json::to_string(target_origin).unwrap_or_else(|_| "\"\"".to_owned());
    let script = format!(
        "<script data-agena-proxy-shim>({PROXY_RUNTIME_SHIM_BODY})({base_json},{target_json});</script>"
    );
    inject_head_script(html, &script)
}

fn inject_head_script(html: &str, script: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut search_from = 0;
    while let Some(rel_idx) = lower[search_from..].find("<head") {
        let idx = search_from + rel_idx;
        let after = idx + 5;
        let next_byte = lower.as_bytes().get(after).copied();
        if matches!(next_byte, Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/'))
            && let Some(close_rel) = lower[after..].find('>')
        {
            let insert_at = after + close_rel + 1;
            let mut out = String::with_capacity(html.len() + script.len());
            out.push_str(&html[..insert_at]);
            out.push_str(script);
            out.push_str(&html[insert_at..]);
            return out;
        }
        search_from = after;
    }
    let mut out = String::with_capacity(html.len() + script.len());
    out.push_str(script);
    out.push_str(html);
    out
}

pub(crate) fn apply_opaque_document_headers(headers: &mut HeaderMap, workbench_origin: &str) {
    let csp = format!(
        "frame-ancestors 'self' {workbench_origin}; sandbox allow-scripts allow-forms allow-downloads allow-popups allow-modals"
    );
    if let Ok(value) = HeaderValue::from_str(&csp) {
        headers.append(header::CONTENT_SECURITY_POLICY, value);
    }
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("cross-origin"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
}

pub(crate) fn apply_subresource_headers(headers: &mut HeaderMap) {
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("cross-origin"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
}

fn decode_relative_subpath(raw_tail: &str) -> ApiResult<PathBuf> {
    if raw_tail.contains('\\') || raw_tail.contains('\0') {
        return Err(AppError::forbidden("invalid preview path"));
    }
    let mut rel = PathBuf::new();
    for raw_segment in raw_tail.split('/') {
        if raw_segment.is_empty() {
            continue;
        }
        let decoded = urlencoding::decode(raw_segment)
            .map_err(|_| AppError::bad_request("invalid percent-encoding in preview path"))?;
        if decoded.is_empty() || decoded == "." {
            continue;
        }
        if decoded == ".."
            || decoded.contains('/')
            || decoded.contains('\\')
            || decoded.chars().any(|ch| ch == '\0' || ch.is_control())
            || is_sensitive_segment(&decoded)
        {
            return Err(AppError::forbidden("preview path segment is not allowed"));
        }
        rel.push(decoded.as_ref());
    }
    Ok(rel)
}

fn verify_within_root_and_clean(canonical: &Path, canonical_root: &Path) -> ApiResult<()> {
    if !canonical.starts_with(canonical_root) {
        return Err(AppError::forbidden("preview path escapes root directory"));
    }
    let rel = canonical
        .strip_prefix(canonical_root)
        .map_err(|_| AppError::forbidden("preview path escapes root directory"))?;
    for component in rel.components() {
        match component {
            Component::Normal(part) => {
                if let Some(text) = part.to_str()
                    && is_sensitive_segment(text)
                {
                    return Err(AppError::forbidden(
                        "preview path references a sensitive directory or file",
                    ));
                }
            }
            Component::CurDir => {}
            _ => return Err(AppError::forbidden("invalid preview path component")),
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParsedRange {
    Satisfiable { start: u64, end: u64 },
    Unsatisfiable,
}

fn parse_single_byte_range(header_value: &str, file_len: u64) -> ParsedRange {
    let trimmed = header_value.trim();
    let Some(spec) = trimmed
        .strip_prefix("bytes=")
        .or_else(|| trimmed.strip_prefix("BYTES="))
    else {
        return ParsedRange::Unsatisfiable;
    };
    let spec = spec.trim();
    if spec.is_empty() || spec.contains(',') {
        return ParsedRange::Unsatisfiable;
    }
    if file_len == 0 {
        return ParsedRange::Unsatisfiable;
    }
    let Some((start_str, end_str)) = spec.split_once('-') else {
        return ParsedRange::Unsatisfiable;
    };
    let start_str = start_str.trim();
    let end_str = end_str.trim();

    if start_str.is_empty() {
        let Ok(suffix) = end_str.parse::<u64>() else {
            return ParsedRange::Unsatisfiable;
        };
        if suffix == 0 {
            return ParsedRange::Unsatisfiable;
        }
        let start = file_len.saturating_sub(suffix);
        return ParsedRange::Satisfiable {
            start,
            end: file_len - 1,
        };
    }

    let Ok(start) = start_str.parse::<u64>() else {
        return ParsedRange::Unsatisfiable;
    };
    if start >= file_len {
        return ParsedRange::Unsatisfiable;
    }
    let end = if end_str.is_empty() {
        file_len - 1
    } else {
        let Ok(parsed_end) = end_str.parse::<u64>() else {
            return ParsedRange::Unsatisfiable;
        };
        if parsed_end < start {
            return ParsedRange::Unsatisfiable;
        }
        parsed_end.min(file_len - 1)
    };
    ParsedRange::Satisfiable { start, end }
}

fn redirect_add_trailing_slash(request: &Request<Body>) -> Response {
    let mut location = format!("{}/", request.uri().path());
    if let Some(query) = request.uri().query() {
        location.push('?');
        location.push_str(query);
    }
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::FOUND;
    if let Ok(value) = HeaderValue::from_str(&location) {
        response.headers_mut().insert(header::LOCATION, value);
    }
    response.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    response.headers_mut().insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("*"),
    );
    response.headers_mut().insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("cross-origin"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

fn stream_file_range(file: tokio::fs::File, length: u64) -> Body {
    let stream = async_stream::stream! {
        let mut reader = file.take(length);
        let mut buf = vec![0_u8; STREAM_CHUNK_BYTES];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => yield Ok::<Bytes, std::io::Error>(Bytes::copy_from_slice(&buf[..n])),
                Err(error) => {
                    yield Err(error);
                    break;
                }
            }
        }
    };
    Body::from_stream(stream)
}

pub(crate) async fn serve_static_preview(
    lease: &PreviewPathLease,
    canonical_root: &Path,
    request: Request<Body>,
) -> ApiResult<Response> {
    let method = request.method().clone();
    if method != Method::GET && method != Method::HEAD {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return Ok(response);
    }

    let raw_path = request.uri().path();
    let prefix = format!("/_preview/{}", lease.token);
    let tail = raw_path
        .strip_prefix(&prefix)
        .ok_or_else(|| AppError::forbidden("invalid preview path"))?;
    let has_trailing_slash = raw_path.ends_with('/');
    let rel_tail = tail.strip_prefix('/').unwrap_or(tail);
    let rel_path = decode_relative_subpath(rel_tail)?;

    let candidate = if rel_path.as_os_str().is_empty() {
        canonical_root.to_path_buf()
    } else {
        canonical_root.join(&rel_path)
    };

    let mut canonical = tokio::fs::canonicalize(&candidate).await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            AppError::not_found("preview asset not found")
        } else {
            AppError::forbidden("unable to resolve preview asset")
        }
    })?;
    verify_within_root_and_clean(&canonical, canonical_root)?;

    let mut meta = tokio::fs::metadata(&canonical)
        .await
        .map_err(|_| AppError::not_found("preview asset not found"))?;
    if meta.is_dir() {
        if !has_trailing_slash {
            return Ok(redirect_add_trailing_slash(&request));
        }
        let index_candidate = canonical.join("index.html");
        canonical = tokio::fs::canonicalize(&index_candidate)
            .await
            .map_err(|_| AppError::not_found("directory index.html not found"))?;
        verify_within_root_and_clean(&canonical, canonical_root)?;
        meta = tokio::fs::metadata(&canonical)
            .await
            .map_err(|_| AppError::not_found("directory index.html not found"))?;
    }

    if !meta.is_file() {
        return Err(AppError::not_found("preview asset is not a regular file"));
    }

    let mime = mime_for_path(&canonical).ok_or_else(|| {
        AppError::unsupported_media_type("unsupported media type for static preview")
    })?;

    let file_len = meta.len();
    let range_header = request
        .headers()
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(mime.content_type),
    );
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if mime.is_sandboxed_doc {
        apply_opaque_document_headers(&mut headers, &lease.workbench_origin);
    } else {
        apply_subresource_headers(&mut headers);
    }

    if let Some(range_raw) = range_header {
        return match parse_single_byte_range(&range_raw, file_len) {
            ParsedRange::Unsatisfiable => {
                headers.insert(
                    header::CONTENT_RANGE,
                    HeaderValue::from_str(&format!("bytes */{file_len}"))
                        .expect("valid content-range"),
                );
                let mut response = Response::new(Body::empty());
                *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
                *response.headers_mut() = headers;
                Ok(response)
            }
            ParsedRange::Satisfiable { start, end } => {
                let len = end - start + 1;
                headers.insert(
                    header::CONTENT_RANGE,
                    HeaderValue::from_str(&format!("bytes {start}-{end}/{file_len}"))
                        .expect("valid content-range"),
                );
                headers.insert(
                    header::CONTENT_LENGTH,
                    HeaderValue::from_str(&len.to_string()).expect("valid content-length"),
                );
                let body = if method == Method::HEAD {
                    Body::empty()
                } else {
                    let mut file = tokio::fs::File::open(&canonical)
                        .await
                        .map_err(|_| AppError::not_found("preview asset not found"))?;
                    file.seek(std::io::SeekFrom::Start(start))
                        .await
                        .map_err(|error| {
                            AppError::internal(format!("seek preview asset: {error}"))
                        })?;
                    stream_file_range(file, len)
                };
                let mut response = Response::new(body);
                *response.status_mut() = StatusCode::PARTIAL_CONTENT;
                *response.headers_mut() = headers;
                Ok(response)
            }
        };
    }

    if mime.is_html && file_len <= MAX_SHIM_HTML_BYTES {
        let raw_bytes = tokio::fs::read(&canonical)
            .await
            .map_err(|_| AppError::not_found("preview asset not found"))?;
        let text = String::from_utf8_lossy(&raw_bytes);
        let injected = inject_storage_shim(&text);
        let len = injected.len();
        headers.insert(
            header::CONTENT_LENGTH,
            HeaderValue::from_str(&len.to_string()).expect("valid content-length"),
        );
        let body = if method == Method::HEAD {
            Body::empty()
        } else {
            Body::from(injected)
        };
        let mut response = Response::new(body);
        *response.status_mut() = StatusCode::OK;
        *response.headers_mut() = headers;
        return Ok(response);
    }

    headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&file_len.to_string()).expect("valid content-length"),
    );
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        let file = tokio::fs::File::open(&canonical)
            .await
            .map_err(|_| AppError::not_found("preview asset not found"))?;
        stream_file_range(file, file_len)
    };
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::OK;
    *response.headers_mut() = headers;
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::preview::static_lease::PreviewLeaseTarget;

    fn test_lease(root: &Path) -> PreviewPathLease {
        PreviewPathLease {
            token: "test-token-123".to_owned(),
            target: PreviewLeaseTarget::StaticDir {
                canonical_root: root.to_path_buf(),
                entry_rel_path: "index.html".to_owned(),
            },
            workbench_origin: "https://agena.example.com".to_owned(),
            expires_at: i64::MAX,
        }
    }

    #[tokio::test]
    async fn serves_html_with_sandbox_csp_and_storage_shim_and_subresources_with_cors() {
        let dir = tempfile::tempdir().unwrap();
        let canonical = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::write(
            canonical.join("index.html"),
            "<!doctype html><html><head><title>Hi</title></head><body>Hello</body></html>",
        )
        .unwrap();
        std::fs::write(canonical.join("app.js"), "console.log('hi');").unwrap();
        std::fs::write(canonical.join("secret.sh"), "echo secret").unwrap();
        std::fs::create_dir_all(canonical.join(".git")).unwrap();
        std::fs::write(canonical.join(".git/config"), "[core]").unwrap();
        std::fs::write(canonical.join(".env"), "API_KEY=123").unwrap();

        let lease = test_lease(&canonical);

        // HTML document
        let req = Request::builder()
            .uri("/_preview/test-token-123/index.html")
            .body(Body::empty())
            .unwrap();
        let resp = serve_static_preview(&lease, &canonical, req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let csp = resp.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap();
        assert!(csp.contains("frame-ancestors 'self' https://agena.example.com"));
        assert!(csp.contains(
            "sandbox allow-scripts allow-forms allow-downloads allow-popups allow-modals"
        ));
        assert!(!csp.contains("allow-same-origin"));
        assert_eq!(resp.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(resp.headers()[header::REFERRER_POLICY], "no-referrer");
        assert_eq!(resp.headers()[header::CACHE_CONTROL], "private, no-store");
        let body = axum::body::to_bytes(resp.into_body(), 65536).await.unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(text.contains("<head><script>"));
        assert!(text.contains("localStorage"));

        // Non-HTML subresource
        let req = Request::builder()
            .uri("/_preview/test-token-123/app.js")
            .body(Body::empty())
            .unwrap();
        let resp = serve_static_preview(&lease, &canonical, req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        assert_eq!(
            resp.headers()["cross-origin-resource-policy"],
            "cross-origin"
        );
        assert!(!resp.headers().contains_key(header::CONTENT_SECURITY_POLICY));

        // Unsupported extension -> 415
        let req = Request::builder()
            .uri("/_preview/test-token-123/secret.sh")
            .body(Body::empty())
            .unwrap();
        let err = serve_static_preview(&lease, &canonical, req)
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::UnsupportedMediaType { .. }));

        // Sensitive segments -> 403
        for blocked in [
            "/_preview/test-token-123/.git/config",
            "/_preview/test-token-123/.env",
            "/_preview/test-token-123/../etc/passwd",
        ] {
            let req = Request::builder().uri(blocked).body(Body::empty()).unwrap();
            let err = serve_static_preview(&lease, &canonical, req)
                .await
                .unwrap_err();
            assert!(matches!(err, AppError::Forbidden { .. }), "{blocked}");
        }
    }

    #[tokio::test]
    async fn supports_directory_redirect_head_and_byte_ranges() {
        let dir = tempfile::tempdir().unwrap();
        let canonical = std::fs::canonicalize(dir.path()).unwrap();
        let sub = canonical.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("index.html"), "<html>ok</html>").unwrap();
        std::fs::write(canonical.join("data.txt"), "0123456789").unwrap();

        let lease = test_lease(&canonical);

        // Directory without trailing slash -> 302
        let req = Request::builder()
            .uri("/_preview/test-token-123/sub")
            .body(Body::empty())
            .unwrap();
        let resp = serve_static_preview(&lease, &canonical, req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FOUND);
        assert_eq!(
            resp.headers()[header::LOCATION],
            "/_preview/test-token-123/sub/"
        );

        // Directory with trailing slash -> serves index.html
        let req = Request::builder()
            .uri("/_preview/test-token-123/sub/")
            .body(Body::empty())
            .unwrap();
        let resp = serve_static_preview(&lease, &canonical, req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // HEAD request
        let req = Request::builder()
            .method(Method::HEAD)
            .uri("/_preview/test-token-123/data.txt")
            .body(Body::empty())
            .unwrap();
        let resp = serve_static_preview(&lease, &canonical, req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()[header::CONTENT_LENGTH], "10");
        assert_eq!(resp.headers()[header::ACCEPT_RANGES], "bytes");
        let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
        assert!(body.is_empty());

        // Range 206
        let req = Request::builder()
            .uri("/_preview/test-token-123/data.txt")
            .header(header::RANGE, "bytes=2-5")
            .body(Body::empty())
            .unwrap();
        let resp = serve_static_preview(&lease, &canonical, req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(resp.headers()[header::CONTENT_RANGE], "bytes 2-5/10");
        assert_eq!(resp.headers()[header::CONTENT_LENGTH], "4");
        let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
        assert_eq!(&body[..], b"2345");

        // Unsatisfiable range -> 416
        let req = Request::builder()
            .uri("/_preview/test-token-123/data.txt")
            .header(header::RANGE, "bytes=50-60")
            .body(Body::empty())
            .unwrap();
        let resp = serve_static_preview(&lease, &canonical, req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(resp.headers()[header::CONTENT_RANGE], "bytes */10");
    }

    #[test]
    fn inject_storage_shim_places_after_head_or_at_start() {
        let with_head = "<html><HEAD lang=\"en\"><title>x</title></HEAD></html>";
        let injected = inject_storage_shim(with_head);
        assert!(injected.starts_with("<html><HEAD lang=\"en\"><script>"));

        let without_head = "<div>bare fragment</div>";
        let injected = inject_storage_shim(without_head);
        assert!(injected.starts_with("<script>"));
        assert!(injected.ends_with("<div>bare fragment</div>"));
    }
}
