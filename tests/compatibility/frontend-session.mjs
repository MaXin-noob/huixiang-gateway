// Actual frontend Gateway class compiled from the existing checkout; local loopback only.
import assert from 'node:assert/strict';
import {pathToFileURL} from 'node:url';
const [bundle, gatewayPort, firstPort, secondPort] = process.argv.slice(2);
for (const p of [gatewayPort, firstPort, secondPort]) assert.ok(/^\d+$/.test(p) && Number(p)>0 && Number(p)<65536);
globalThis.window=globalThis;
globalThis.document={hidden:false};
const {Gateway}=await import(pathToFileURL(bundle).href);
let identity, firstUid, phase=0, serverPing=false;
const done=Promise.withResolvers();
const gw=new Gateway('ws://127.0.0.1:'+gatewayPort+'/ws','',{
  onIdentity(v){identity=v;},
  onServerPing(){serverPing=true;},
  onState(s){
    try{
      if(phase===0 && s.phase==='connected' && s.ownChannel===1 && s.tree?.[0]?.clients?.[0]?.badges?.[0]===42){
        assert.equal(s.serverName,'Before');assert.ok(identity);assert.equal(s.clientCount,2);
        firstUid=s.voiceUid;assert.ok(firstUid);phase=1;
      }else if(phase===1 && s.phase==='idle' && s.disconnect){
        assert.equal(s.disconnect.reason,'SHUT_DOWN');assert.equal(s.disconnect.retryable,true);assert.ok(serverPing);
        phase=2;
        gw.connect({host:'127.0.0.1',port:Number(secondPort),nickname:'guest',password:'',identity,guest:true},42,firstUid);
      }else if(phase===2 && s.phase==='connected' && s.ownChannel===1 && s.tree?.[0]?.clients?.[0]?.badges?.[0]===42){
        assert.equal(s.serverName,'After');assert.equal(s.recovery,42);assert.equal(s.voiceUid,firstUid);
        assert.equal(s.inputMuted,true);assert.equal(gw.supportsRecovery,true);phase=3;gw.leave();done.resolve();
      }
    }catch(e){done.reject(e)}
  },
  onError(message){done.reject(new Error(message))},
  onClose(){if(phase<3)done.reject(new Error('unexpected WS close'))}
});
const deadline=setTimeout(()=>done.reject(new Error('frontend session deadline')),12000);
try{
  await gw.open();gw.connect({host:'127.0.0.1',port:Number(firstPort),nickname:'guest',password:'',identity:null,guest:true});
  await done.promise;await new Promise(r=>setTimeout(r,150));console.log('ACTUAL_FRONTEND_GATEWAY_RECOVERY=PASS');
}finally{clearTimeout(deadline);gw.close()}
