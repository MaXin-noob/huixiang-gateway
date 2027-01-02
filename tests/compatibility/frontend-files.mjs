import assert from 'node:assert/strict';
import {pathToFileURL} from 'node:url';
const [bundle,url,port]=process.argv.slice(2);assert.match(url,/^ws:\/\/127\.0\.0\.1:\d+\/ws$/);assert.ok(/^\d+$/.test(port)&&Number(port)>0&&Number(port)<65536);
globalThis.window=globalThis;globalThis.document={hidden:false};
const {Gateway}=await import(pathToFileURL(bundle).href);
const states=[],files=[];const gw=new Gateway(url,'',{onState:s=>states.push(s),onFiles:f=>files.push(f)});
const wait=async(get,label)=>{const end=Date.now()+6000;while(Date.now()<end){const v=get();if(v)return v;await new Promise(r=>setTimeout(r,5));}throw Error(label);};
try{
 await gw.open();gw.connect({host:'127.0.0.1',port:Number(port),nickname:'guest',password:'synthetic',channel:'Lobby',channelPassword:'test',identity:null,guest:true});
 const state=await wait(()=>states.find(s=>s.phase==='connected'&&s.ownChannel===1&&s.server?.bannerUrl),'connected and banner');
 gw.listFiles(1,'/');const f=await wait(()=>files.shift(),'files');assert.equal(f.error,null);assert.equal(f.cid,1);assert.equal(f.path,'/');assert.ok(f.entries.some(e=>e.name==='small.bin'&&e.size===8));
 const http=url.replace('ws://','http://').replace(/\/ws$/,'');
 const response=await fetch(http+'/files/download?cid=1&path=/small.bin',{headers:{'X-File-Token':state.fileToken},signal:AbortSignal.timeout(5000)});
 assert.equal(response.status,200);assert.equal(await response.text(),'small-ok');
 gw.leave();await new Promise(r=>setTimeout(r,200));console.log('ACTUAL_FRONTEND_FILES=PASS');
}finally{gw.close();}
