// Original TypeScript bundles, no provider SDK and no capture. Requests cannot leave loopback.
import assert from 'node:assert/strict';
import {pathToFileURL} from 'node:url';
const [gatewayBundle,rtcBundle,wsUrl,port,provider]=process.argv.slice(2);
assert.match(wsUrl,/^ws:\/\/127\.0\.0\.1:\d+\/ws$/);assert.ok(Number(port)>0&&Number(port)<65536);
assert.ok(['livekit','volcengine'].includes(provider));
globalThis.window=globalThis;globalThis.document={hidden:false};
const http=wsUrl.replace('ws:','http:').replace(/\/ws$/,'');const fetchNative=globalThis.fetch;
globalThis.fetch=(path,opts)=>{const target=new URL(path,http);assert.equal(target.origin,http);assert.ok(['/rtc/token','/rtc/state'].includes(target.pathname));return fetchNative(target,opts);};
const {Gateway}=await import(pathToFileURL(gatewayBundle).href);
const {fetchLiveKitToken,reportLivePublishing}=await import(pathToFileURL(rtcBundle).href);
const states=[],live=[],streams=[];
const wait=async(fn,label)=>{const end=Date.now()+6000;while(Date.now()<end){const v=fn();if(v)return v;await new Promise(r=>setTimeout(r,10));}throw Error(label+" observed="+JSON.stringify({phases:states.map(s=>s.phase),live:live.map(s=>s.event),streams:streams.map(s=>s.event)}));};
const gw=new Gateway(wsUrl,'rtc-test',{onState:v=>states.push(v),onWebLive:v=>live.push(v),onStream:v=>streams.push(v)});
try{
 await gw.open();gw.connect({host:'127.0.0.1',port:Number(port),nickname:'guest',password:'',identity:null,guest:true});
 const state=await wait(()=>states.find(v=>v.phase==='connected'&&v.ownChannel===1),'join');
 for(const publish of [false,true]){const r=await fetchLiveKitToken(state.fileToken,publish);assert.equal(r.ok,true);assert.equal(r.provider,provider);assert.ok(r.token);if(provider==='livekit'){assert.equal(r.url,'wss://rtc.fixture.invalid');}else{assert.equal(r.userId,publish?'p7':'v7');assert.match(r.room,/^r_[a-f0-9]{24}$/);}}
 await reportLivePublishing(state.fileToken,true);assert.equal((await wait(()=>live.find(x=>x.event==='started'),'start')).from,7);
 gw.stream({act:'share',kind:2,name:'fixture',audio:false});assert.equal((await wait(()=>streams.find(x=>x.event==='started'),'native start')).streamId,'front');
 gw.stream({act:'stop'});await wait(()=>streams.find(x=>x.event==='stopped'),'native stop');
 await reportLivePublishing(state.fileToken,false);assert.equal((await wait(()=>live.find(x=>x.event==='stopped'),'stop')).from,7);
 await wait(()=>states.find(v=>v.serverName==='RtcStopAck'),'TS stop confirmation');
 gw.leave();console.log('ACTUAL_FRONTEND_RTC=PASS '+provider);
}finally{gw.close();}
