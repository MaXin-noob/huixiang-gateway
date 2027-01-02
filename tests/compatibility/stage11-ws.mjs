// Real WS to two standalone loopback processes, with neither a TS connection nor an account.
import assert from 'node:assert/strict';
async function scenario(port){
 const ws=new WebSocket('ws://127.0.0.1:'+port+'/ws');
 const inbox=[],trace=[]; let wake;
 const put = o => {inbox.push(o);wake?.();};
 ws.onmessage=e=>put(JSON.parse(e.data));
 const closed=new Promise(resolve=>ws.onclose=e=>{put({closed:e.code});resolve(e.code)});
 const send=v=>ws.send(JSON.stringify(v));
 const next=async()=>{const until=Date.now()+3000;while(!inbox.length){const ms=until-Date.now();if(ms<=0)throw Error('WS local event timeout, after '+trace.map(x=>x.t).join(','));await new Promise(resolve=>{const timer=setTimeout(resolve,ms);wake=()=>{clearTimeout(timer);resolve()}});wake=null;}return inbox.shift();};
 async function step(cmd, expected){send(cmd);const events=[];for(const t of expected){const m=await next();assert.equal(m.t,t,'after '+cmd.t+'/'+(cmd.act??''));events.push(m);trace.push(m);}return events;}
 try {
   await new Promise((resolve,reject)=>{ws.onopen=resolve;ws.onerror=reject;});
   await step({t:'auth',token:'stage2-fixture-token'},['ready']);
   const logout=await step({t:'account',act:'logout'},['cloud','account','bookmarks','contacts']);
   // A file token is random even for an anonymous tab: validate its exact hex format
   // and identity across messages before replacing the value (never dump it).
   send({t:'leave'});const snapshot=await next();
   assert.equal(snapshot.t,'state');assert.equal(snapshot.phase,'idle');
   const token=logout[1].fileToken; logout[1].fileToken='<current-session-file-token>';
   assert.ok(typeof token==='string' && /^[0-9a-f]{32}$/.test(token));
   assert.ok(snapshot.fileToken===token && snapshot.avatarToken!==token && /^[0-9a-f]{32}$/.test(snapshot.avatarToken));
   await step({t:'cloud',act:'connect'},['cloud']);
   await step({t:'cloud',act:'open',friendId:'@friend:fixture.invalid'},['cloudChat']);
   await step({t:'cloud',act:'send',roomId:'!test:fixture.invalid',text:'synthetic'},['cloudSend']);
   await step({t:'cloud',act:'disconnect'},['cloud']);
   await step({t:'events'},['serverEvents']);await step({t:'ping',v:17},['pong']);
   // Compare every remaining field, exact order and error text after token correlation.
   ws.close(1000,'done');assert.equal(await closed,1000);return trace;
 }finally{if(ws.readyState<2)ws.close();}
}
export async function compareSignedOut(k,r){
 const [before,after]=await Promise.all([scenario(k),scenario(r)]);
 assert.deepEqual(after,before);console.log('WS SIGNED_OUT PASS',before.map(x=>x.t).join(' '));
}
