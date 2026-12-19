import { el, h, notify } from '../api.js';

const THEME_KEY = 'of_sf_admin_theme';
const PALETTE_KEY = 'of_sf_admin_palette';
const PERF_KEY = 'of_sf_admin_perf';
export const PALETTES = [
  { id: 'mint', name: '森屿薄荷', short: '森屿绿' },
  { id: 'azure', name: '晴海蔚蓝', short: '晴海蓝' },
  { id: 'nebula', name: '星云紫晶', short: '星云紫' },
  { id: 'sakura', name: '樱庭粉霞', short: '樱花粉' },
  { id: 'amber', name: '琥珀暖阳', short: '琥珀金' },
  { id: 'slate', name: '极简冷灰', short: '极简灰' },
];

function read(key) {
  try { return localStorage.getItem(key); } catch { return null; }
}
function save(key, value) {
  try { localStorage.setItem(key, value); } catch { /* Preferences remain in this tab. */ }
}

export function applyPalette(paletteId, announce = false) {
  const palette = PALETTES.find(p => p.id === paletteId) || PALETTES[0];
  document.documentElement.dataset.palette = palette.id;
  for (const dot of el('palette-bar').children) {
    dot.setAttribute('aria-pressed', String(dot.dataset.swatch === palette.id));
  }
  if (announce) {
    save(PALETTE_KEY, palette.id);
    notify('已切换为' + palette.name, 1500, 'ok');
  }
}

function bindSwitch(id, key, field, enabled, disabled) {
  const button = el(id);
  const root = document.documentElement;
  function render(on) {
    root.dataset[field] = on ? enabled : disabled;
    button.setAttribute('aria-checked', String(on));
  }
  render(read(key) === enabled);
  button.addEventListener('click', () => {
    render(root.dataset[field] !== enabled);
    save(key, root.dataset[field]);
  });
}

export function installAppearance() {
  el('realm-host').textContent = location.host;
  const palette = el('palette-bar');
  palette.replaceChildren(...PALETTES.map(({id, name, short}) =>
    h('button', {type:'button', class:'swatch-dot', dataset:{swatch:id},
      title:name, onClick:()=>applyPalette(id, true)}, short)));
  applyPalette(read(PALETTE_KEY));
  bindSwitch('theme-toggle', THEME_KEY, 'theme', 'dark', 'light');
  bindSwitch('perf-toggle', PERF_KEY, 'perf', 'glass', 'lite');

  const display = el('display-settings');
  function dismiss(event) {
    if (display.open && !display.contains(event.target)) display.open = false;
  }
  document.addEventListener('pointerdown', dismiss);
  document.addEventListener('focusin', dismiss);
  display.addEventListener('keydown', event => {
    if (display.open && event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      display.open = false;
      display.querySelector('summary').focus();
    }
  });
}
