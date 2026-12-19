import { h } from '../../api.js';
import { bytes, sum } from './metrics.js';

function svg(name, attrs) {
  const el = document.createElementNS('http://www.w3.org/2000/svg', name);
  for (const [key,value] of Object.entries(attrs)) el.setAttribute(key, value);
  return el;
}

// Draw one measured bar per provider interval. Missing periods get a separate tick.
export function histogram(points, title, compact = false) {
  const total = sum(points);
  if (total == null) return h('div','line-chart-empty','这段时间没有上报记录');
  const width = 420, height = compact ? 44 : 106;
  const column = width / points.length;
  const peak = Math.max(1, ...points.map(([,v])=>v ?? 0));
  const chart = svg('svg',{viewBox:'0 0 '+width+' '+(height+4),preserveAspectRatio:'none',
    role:'img','aria-label':title+'，合计 '+bytes(total),class:compact?'line-mini':'line-graph'});
  if (!compact) {
    for (const y of [2, height/2, height+1]) {
      chart.append(svg('line',{x1:0,y1:y,x2:width,y2:y,class:'line-grid'}));
    }
  }
  const output=h('output','line-bucket');
  const description = ([label, value]) => label+' · '+(value == null?'无记录':bytes(value));
  const peakPoint=points.reduce((a,b)=>(b[1]??-1)>(a[1]??-1)?b:a);
  const reset=()=>{output.textContent='最高用量 '+description(peakPoint);};
  reset();
  points.forEach((p,i)=>{
    const value=p[1], size=value==null?2:Math.max(2,value/peak*(height-2));
    const group=svg('g',{class:value==null?'line-gap':'line-column'});
    const hint=svg('title',{});
    hint.textContent=description(p);
    group.append(hint,svg('rect',{x:i*column+column*.15,y:height-size+1,width:column*.7,height:size,rx:2}),
      svg('rect',{x:i*column,y:0,width:column,height:height+3,fill:'transparent'}));
    group.addEventListener('pointerenter',()=>{output.textContent=description(p);});
    chart.append(group);
  });
  chart.addEventListener('pointerleave',reset);
  if (compact) return chart;
  const labels=[0,Math.floor(points.length/2),points.length-1].map(i=>
    h('span', null,points.length>7?points[i][0].slice(-5):points[i][0]));
  return h('div','line-chart', output, chart, h('div','line-axis',labels));
}

export function measurements(points) {
  const present=points.filter(p=>p[1]!=null);
  if (!present.length) return null;
  return h('details','line-measures',h('summary',null,'查看 '+present.length+' 条用量记录'),
    h('dl',null,present.reverse().map(([label,val])=>h('div',null,h('dt',null,label),h('dd',null,bytes(val))))));
}
