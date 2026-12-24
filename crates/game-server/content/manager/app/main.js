import { installAppearance } from './appearance.js';
import { installNavigation } from './navigation.js';
import { createRouter } from './router.js';
import { installSession } from './session.js';

installAppearance();
const router = createRouter(() => navigation.draw(), tel => navigation.updateTelemetry(tel),
  () => session.standby());
const navigation = installNavigation(router);
const session = installSession(router, navigation);
document.body.dataset.ready = '1';
