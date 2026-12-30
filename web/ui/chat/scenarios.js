import { api } from '../api/client.js';
import { $, esc, inputEl } from '../shared/dom.js';
import { state } from '../state/store.js';

const specs = {
  dcf: {
    name:'现金流折现', axes:['discount_pct','terminal_pct'], focus:['per_share','ev','terminal_share_pct'],
    fields:[
      ['fcff','基期企业自由现金流',120],['years','预测年数',5],['growth_pct','预测期年增速',8],
      ['discount_pct','折现率 WACC',11],['terminal_pct','永续增速',3],['net_debt','净债务',180],['shares','股数',80],
    ],
    hint:'金额和股数用同一数量级。例如，现金流和净债务填亿元，股数就填亿股。'
  },
  margin: {
    name:'量价与毛利',axes:['volume_change_pct','price_change_pct'],focus:['revenue_change_pct','gross_change_pct','margin_pct'],
    fields:[['price','原单价',50],['unit_cost','原单位成本',30],['volume_change_pct','销量变化',20],['price_change_pct','单价变化',-10],['cost_change_pct','单位成本变化',5]],
    hint:'变化率用百分数填写。下降 10% 填 −10。若只有毛利率，可设原单价为 1，原单位成本为 1 减原毛利率。'
  },
  capacity: {
    name:'产能与良率',axes:['utilization_pct','yield_pct'],focus:['old_output','new_output','output_change_pct'],
    fields:[['capacity_change_pct','理论产能变化',15],['old_utilization_pct','原利用率',75],['utilization_pct','新利用率',72],['old_yield_pct','原良率',86],['yield_pct','新良率',90]],
    hint:'按原产能 100 计算。利用率和良率填各期绝对比例。例如从 75% 变为 72%，新利用率填 72。'
  },
  portfolio: {
    name:'组合风险',axes:['weight_a_pct','correlation'],focus:['return_pct','volatility_pct','perfect_corr_pct'],
    fields:[['weight_a_pct','A 权重',40],['correlation','相关系数',0.25],['return_a_pct','A 预期收益率',12],['return_b_pct','B 预期收益率',6],['volatility_a_pct','A 波动率',24],['volatility_b_pct','B 波动率',16]],
    hint:'A、B 权重合计 100%。相关系数填 −1 到 1，其他数字用百分数。'
  }
};
const pct = key => key.endsWith('_pct') ? '%' : '';
const format = (v,digits=2) => v == null ? '—' : Number(v).toLocaleString('zh-CN',{minimumFractionDigits:digits,maximumFractionDigits:digits});
const signed = v => (Number(v)>0 ? '+' : '')+format(v);
const exact = v => v == null ? '未定义' : String(v);
const metricText = m => m.value == null ? '未定义' : format(m.value,m.key==='variance'?6:2) + m.unit;

function gridHTML(data) {
  const s=data.sensitivity;
  const metric=data.metrics.find(m=>m.key===s.metric);
  const middle=metric.value;
  const spread=Math.max(0,...s.values.flat().filter(x=>x!=null).map(x=>Math.abs(Number(x)-Number(middle))));
  const body = s.values.map((r,i)=>'<tr><th scope="row">'+format(s.rows[i])+'</th>'+r.map((v,j)=>{
    const relative=spread && middle!=null ? (Number(v)-Number(middle))/spread : 0;
    const rgb=relative<0 ? '183,102,25' : '27,114,111';
    const fill= v == null ? '' : 'background:rgba('+rgb+','+(0.05+Math.abs(relative)*0.26)+')';
    const shown=v==null ? '—' : '<button type="button" data-grid-row="'+i+'" data-grid-column="'+j+'" title="采用这组参数">'+format(v)+'</button>';
    return '<td class="'+(i===2&&j===2?'focus-cell':'')+'" style="'+fill+'" title="'+esc(exact(v))+'">'+shown+'</td>';
  }).join('')+'</tr>').join('');
  return '<h3>'+esc(metric.label+metric.unit)+' · 敏感性分析</h3>'+
    '<div class="scenario-axis">行　'+esc(s.row)+'　　 列　'+esc(s.column)+'</div>'+
    '<div class="scenario-scroll"><table class="scenario-grid"><thead><tr><th></th>'+
    s.columns.map(v=>'<th scope="col">'+format(v)+'</th>').join('')+'</tr></thead><tbody>'+body+'</tbody></table></div>'+
    '<p class="scenario-note">方框标出当前输入。点选数值可切换参数。青色较高，棕色较低，横线表示无效或无定义。</p>';
}
function renderResult(data) {
  const metrics=specs[data.inputs.kind].focus.map(k=>data.metrics.find(m=>m.key===k));
  const delta = m => m.delta==null ? '—' : signed(m.delta)+m.delta_unit+(m.relative_pct!=null?'（'+signed(m.relative_pct)+'%）':'');
  const tiles=metrics.map(m=>'<div><span>'+esc(m.label)+'</span><strong>'+esc(metricText(m))+'</strong>'+
    (data.baseline?'<small>较基准 '+esc(delta(m))+'</small>':'')+'</div>').join('');
  const rows=data.metrics.map(m=>'<tr><th>'+esc(m.label)+'</th><td title="'+esc(exact(m.value))+'">'+esc(metricText(m))+'</td>'+
    (data.baseline?'<td>'+esc(metricText({...m,value:m.base}))+'</td><td>'+esc(delta(m))+'</td>':'')+
    '<td>'+esc(m.formula)+'</td></tr>').join('');
  return '<div class="scenario-metrics">'+tiles+'</div>'+
    data.warnings.map(w=>'<p class="scenario-warning">'+esc(w)+'</p>').join('')+gridHTML(data)+
    '<details class="scenario-details"><summary>全部结果与公式</summary><div class="scenario-scroll"><table><thead><tr><th>指标</th><th>当前</th>'+
    (data.baseline?'<th>基准</th><th>较基准</th>':'')+'<th>公式</th></tr></thead><tbody>'+rows+'</tbody></table></div></details>'+
    '<p class="scenario-note">'+esc(data.assumptions)+'</p>';
}
function describe(input) {
  return specs[input.kind].fields.map(([key,name])=>name+input[key]+pct(key)).join('，');
}
function memo(data) {
  const spec=specs[data.inputs.kind];
  return ['【'+spec.name+' · 本地假设测算】',describe(data.inputs),data.baseline?'对照基准为'+describe(data.baseline):'',
    '本地复算得到'+spec.focus.map(k=>data.metrics.find(m=>m.key===k)).map(m=>m.label+metricText(m)).join('，')+'。',
    '请说明结论最敏感的假设、需要的原始证据和可能推翻判断的条件。'].filter(Boolean).join('\n');
}

export function initScenarios() {
  const dialog=$('#scenarioDialog');
  const fields=$('#scenarioFields');
  const panel=$('#scenarioResult');
  const pin=$('#scenarioPin');
  const insert=$('#scenarioInsert');
  const download=$('#scenarioDownload');
  let key='', kind='dcf', current=null, timer, revision=0;
  let models={};
  const disable=()=>{current=null;pin.disabled=true;insert.disabled=true;download.disabled=true;};
  function calculate(delay=0) {
    const id=++revision;
    clearTimeout(timer);
    disable();
    const draft=models[kind];
    const inputs={kind};
    let invalid=false;
    for(const el of fields.querySelectorAll('input')){
      if(!el.validity.valid||!el.value.trim())invalid=true;
      inputs[el.name]=el.name==='years' && el.value!==''?Number(el.value):el.value;
    }
    draft.inputs=inputs;
    if(invalid){panel.removeAttribute('aria-busy');panel.innerHTML='<p class="scenario-warning" role="alert">请补全参数，预测年数须为整数。</p>';return;}
    panel.setAttribute('aria-busy','true');
    panel.innerHTML='<p class="scenario-note">正在本地复算…</p>';
    timer=setTimeout(async()=>{
      try{
        const body=draft.baseline ? {...inputs,baseline:draft.baseline} : inputs;
        const result=await api('/api/scenarios',{method:'POST',body});
        if (id!==revision)return;
        panel.innerHTML=renderResult(result);
        current=result;
        pin.disabled=false;
        insert.disabled=false;
        download.disabled=false;
      } catch(error) {
        if (id===revision) panel.innerHTML='<p role="alert" class="scenario-warning">'+esc(error.message)+'</p>';
      } finally {
        if (id===revision)panel.removeAttribute('aria-busy');
      }
    },delay);
  }
  function show(model) {
    kind=model;
    const spec=specs[kind];
    const draft=models[kind]??={origin:'演示假设',inputs:{kind,...Object.fromEntries(spec.fields.map(([k,,v])=>[k,v]))}};
    $('#scenarioTabs').innerHTML=Object.entries(specs).map(([k,s])=>'<button type="button" data-model="'+k+'" aria-pressed="'+(k===kind)+'">'+s.name+'</button>').join('');
    fields.innerHTML=spec.fields.map(([k,title])=>'<label><span>'+title+(pct(k)?' (%)':'')+'</span><input type="number" name="'+k+'" step="'+(k==='years'?'1':'any')+'" required value="'+esc(draft.inputs[k])+'"></label>').join('');
    $('#scenarioHint').textContent=spec.hint;
    $('#scenarioOrigin').textContent=draft.origin;
    $('#scenarioUnpin').hidden=!draft.baseline;
    $('#scenarioBase').textContent=draft.baseline?'当前基准　'+describe(draft.baseline):'';
    pin.textContent=draft.baseline?'替换基准':'设为基准';
    calculate();
  }
  function open(receipt){
    const next=JSON.stringify([state.project?.id,state.activeSession]);
    if (next!==key){key=next;models={};kind='dcf';}
    if (receipt && Object.hasOwn(specs,receipt.inputs?.kind)){
      kind=receipt.inputs.kind;
      models[kind]={origin:'来自答复，待核对假设',inputs:receipt.inputs,baseline:receipt.baseline};
    }
    show(kind);
    dialog.showModal();
  }
  $('#scenarioOpen').onclick=()=>open();
  $('#scenarioClose').onclick=()=>dialog.close();
  dialog.onclose=()=>{++revision;clearTimeout(timer);};
  $('#scenarioTabs').onclick=e=>{const model=e.target.closest('[data-model]')?.dataset.model;if(model)show(model);};
  $('#scenarioReset').onclick=()=>{delete models[kind];show(kind);};
  fields.oninput=()=>{models[kind].origin='本次输入';$('#scenarioOrigin').textContent='本次输入';calculate(140);};
  pin.onclick=()=>{if(current){models[kind].baseline=current.inputs;show(kind);}};
  $('#scenarioUnpin').onclick=()=>{delete models[kind].baseline;show(kind);};
  panel.onclick=e=>{
    const cell=e.target.closest('[data-grid-row]');
    if (!current || !cell) return;
    const [row,column]=specs[kind].axes;
    const grid=current.sensitivity;
    fields.querySelector('[name="'+row+'"]').value=grid.rows[cell.dataset.gridRow];
    fields.querySelector('[name="'+column+'"]').value=grid.columns[cell.dataset.gridColumn];
    models[kind].origin='来自敏感性分析';
    $('#scenarioOrigin').textContent=models[kind].origin;
    calculate();
  };
  download.onclick=()=>{if(current)exportScenario(current);};
  insert.onclick=()=>{
    if (!current)return;
    inputEl.value=(inputEl.value.trim()?inputEl.value+'\n\n':'')+memo(current);
    inputEl.dispatchEvent(new Event('input',{bubbles:true}));
    dialog.close();
    inputEl.focus();
  };
  $('#thread').addEventListener('click',e=>{
    const btn=e.target.closest('button[data-scenario-turn]');
    if(!btn)return;
    const answer=state.messages.find(m=>m.role==='assistant' && m.turnId===btn.dataset.scenarioTurn);
    const receipt=answer?.scenarios?.[Number(btn.dataset.scenarioIndex)];
    if(receipt)open(receipt);
  });
}

// Use decimal strings straight from the local calculator, without display rounding.
function exportScenario(data) {
  const spec = specs[data.inputs.kind];
  const grid = data.sensitivity;
  const rows = [
    [spec.name,'假设测算',data.assumptions],
    ...data.warnings.map(w=>['提示',w]),
    ['输入假设','单位','当前','基准'],
    ...spec.fields.map(([key,label])=>[label,pct(key),data.inputs[key],data.baseline?.[key]]),
    [],['测算指标','单位','当前','基准','差额','差额单位','相对变化 %','计算公式'],
    ...data.metrics.map(m=>[m.label,m.unit,m.value,m.base,m.delta,m.delta_unit,m.relative_pct,m.formula]),
    [],[data.metrics.find(m=>m.key===grid.metric).label+' · 敏感性分析','空白表示无效或无定义'],
    [grid.row+' / '+grid.column,...grid.columns],
    ...grid.values.map((r,i)=>[grid.rows[i],...r])
  ];
  const csv=rows.map(r=>r.map(v=>'"'+String(v??'').replaceAll('"','""')+'"').join(',')).join('\r\n');
  const a=document.createElement('a');
  a.href=URL.createObjectURL(new Blob(['\uFEFF',csv],{type:'text/csv;charset=utf-8'}));
  a.download=spec.name+'-情景测算.csv';
  a.click();
  setTimeout(()=>URL.revokeObjectURL(a.href),30000);
}
