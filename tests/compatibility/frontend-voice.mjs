// Exercise the actual frontend transport class, not browser capture/playback; loopback-only.
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {pathToFileURL} from 'node:url';
const [bundle, port, first, second, fixture]=process.argv.slice(2);
for(const n of [port,first,second])assert.ok(/^\d+$/.test(n)&&Number(n)>0&&Number(n)<65536);
globalThis.window=globalThis;globalThis.document={hidden:false};
const {Gateway}=await import(pathToFileURL(bundle).href);
const data=JSON.parse(await readFile(fixture,'utf8'));
const opus4=Buffer.from(data.codec4[0],'hex'),opus5=Buffer.from(data.codec5[0],'hex');
const channel=()=>{const states=[],voices=[];const gw=new Gateway('ws://127.0.0.1:'+port+'/ws','',{
 onState(s){states.push(s);},onVoice(codec,id,opus){voices.push({codec,id,data:Buffer.from(opus)});}
});return{gw,states,voices};};
const a=channel(),b=channel();
async function wait(get,message){const deadline=Date.now()+6000;while(Date.now()<deadline){const value=get();if(value)return value;await new Promise(r=>setTimeout(r,5));}throw new Error(message);}
async function voice(peer,codec,id,expected){const got=await wait(()=>peer.voices.shift(),'voice missing');assert.equal(got.codec,codec);assert.equal(got.id,id);assert.deepEqual(got.data,expected);}
try{
 await Promise.all([a.gw.open(),b.gw.open()]);
 a.gw.connect({host:'127.0.0.1',port:Number(first),nickname:'guest',password:'',identity:null,guest:true});
 b.gw.connect({host:'127.0.0.1',port:Number(second),nickname:'friend',password:'',identity:null,guest:true});
 await Promise.all([wait(()=>a.states.find(s=>s.phase==='connected'&&s.ownId===7&&s.ownChannel===1),'A missing'),wait(()=>b.states.find(s=>s.phase==='connected'&&s.ownId===8&&s.ownChannel===1),'B missing')]);
 a.gw.voice(4,opus4);await voice(b,4,7,opus4);a.gw.voice(4,new Uint8Array());await voice(b,4,7,Buffer.alloc(0));
 b.gw.voice(5,opus5);await voice(a,5,8,opus5);b.gw.voice(5,new Uint8Array());await voice(a,5,8,Buffer.alloc(0));
 a.gw.setMuted(true,true);await wait(()=>a.states.find(s=>s.inputMuted&&s.outputMuted),'mute state missing');
 a.gw.voice(4,opus4);a.gw.voice(4,new Uint8Array());await voice(b,4,7,Buffer.alloc(0));
 await new Promise(r=>setTimeout(r,150));assert.equal(b.voices.length,0);
 a.gw.leave();b.gw.leave();await new Promise(r=>setTimeout(r,200));console.log('ACTUAL_FRONTEND_GATEWAY_VOICE=PASS');
}finally{a.gw.close();b.gw.close();}
