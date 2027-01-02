import assert from 'node:assert/strict';
import {pathToFileURL} from 'node:url';
const [bundle,url,port]=process.argv.slice(2);assert.match(url,/^ws:\/\/127\.0\.0\.1:\d+\/ws$/);assert.ok(/^\d+$/.test(port)&&Number(port)>0&&Number(port)<65536);
globalThis.window=globalThis;globalThis.document={hidden:false};
const {Gateway}=await import(pathToFileURL(bundle).href);
const states=[],chats=[],pages=[];
const gw=new Gateway(url,'',{onState:s=>states.push(s),onChat:c=>chats.push(c),onHistory:p=>pages.push(p)});
const wait=async(get,label)=>{const deadline=Date.now()+6000;while(Date.now()<deadline){const v=get();if(v)return v;await new Promise(r=>setTimeout(r,5));}throw new Error(label);};
try{
 await gw.open();gw.connect({host:'127.0.0.1',port:Number(port),nickname:'guest',password:'',identity:null,guest:true});
 await wait(()=>states.find(s=>s.phase==='connected'&&s.ownChannel===1),'connect');
 gw.say('hello 中文 / line\nnext',1);let c=await wait(()=>chats.shift(),'own chat');assert.equal(c.mine,true);assert.equal(c.text,'hello 中文 / line\nnext');
 c=await wait(()=>chats.shift(),'channel reply');assert.equal(c.mine,false);assert.equal(c.text,'reply');
 gw.say('private-out',1,8);c=await wait(()=>chats.shift(),'outgoing DM');assert.equal(c.peerUid,'uid-peer');assert.equal(c.mine,true);
 c=await wait(()=>chats.shift(),'incoming DM');assert.equal(c.peerUid,'uid-peer');assert.equal(c.mine,false);
 gw.history(1,0,1);let p=await wait(()=>pages.shift(),'recent');assert.equal(p.more,true);assert.equal(p.lines[0].text,'reply');
 gw.history(1,p.lines[0].time,30);p=await wait(()=>pages.shift(),'previous');assert.equal(p.more,false);assert.equal(p.lines[0].text,'hello 中文 / line\nnext');
 gw.history(2,0,30);assert.deepEqual((await wait(()=>pages.shift(),'other')).lines,[]);
 gw.say('denied',1);assert.equal((await wait(()=>states.find(s=>s.error),'denial')).error,'没有权限执行这个操作');
 gw.leave();await new Promise(r=>setTimeout(r,200));console.log('ACTUAL_FRONTEND_CHAT=PASS');
}finally{gw.close();}
