import './app.css'
import App from './App.svelte'
import { mount } from 'svelte'
import { getCurrentWindow } from './services/platform/window.js'

const app = mount(App, {
  target: document.getElementById('app'),
})

// Memory investigation only: `VITE_ZOOM_STRESS=1 npm run tauri build` (see devtools/zoomStress.js).
if (import.meta.env.VITE_ZOOM_STRESS === '1') {
  import('./devtools/zoomStress.js')
    .then((stress) => stress.runZoomStress({ closeWindow: () => getCurrentWindow().close() }))
    .catch((err) => console.error("Zoom stress failed:", err));
}

// Cancellation baseline only: `VITE_CANCEL_BASELINE=1 npm run tauri build` (see devtools/cancelBaseline.js).
if (import.meta.env.VITE_CANCEL_BASELINE === '1') {
  import('./devtools/cancelBaseline.js')
    .then((baseline) => baseline.runCancelBaseline({ closeWindow: () => getCurrentWindow().close() }))
    .catch((err) => console.error("Cancel baseline failed:", err));
}

export default app
