// Vorgaben fuer Firefox in RostOS (wird bei jedem Start erneuert)
// Bild: Software-Darstellung, solange es keinen Grafiktreiber gibt
user_pref("gfx.webrender.software", true);
user_pref("layers.acceleration.disabled", true);
// sparsam: wenige Prozesse
user_pref("fission.autostart", false);
user_pref("dom.ipc.processCount", 2);
user_pref("dom.ipc.processPrelaunch.enabled", false);
user_pref("media.rdd-process.enabled", false);
user_pref("network.process.enabled", false);
// keine Telemetrie
user_pref("datareporting.policy.dataSubmissionEnabled", false);
user_pref("datareporting.healthreport.uploadEnabled", false);
user_pref("toolkit.telemetry.enabled", false);
user_pref("app.normandy.enabled", false);
// Titelleiste kommt von RostOS
user_pref("browser.tabs.inTitlebar", 0);
user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("browser.download.dir", "/home/Downloads");
user_pref("browser.download.folderList", 2);
// Webseiten auf Deutsch anfordern
user_pref("intl.accept_languages", "de-DE, de, en-US, en");
// nach einem Absturz normal starten statt nach dem abgesicherten Modus zu fragen
user_pref("toolkit.startup.max_resumed_crashes", -1);
// Sicherheit: nur verschluesselte Seiten (sonst warnt Firefox),
// PDF im geschuetzten Betrachter, lokale Geraete vor Webseiten schuetzen
user_pref("dom.security.https_only_mode", true);
user_pref("browser.download.open_pdf_attachments_inline", true);
user_pref("security.fileuri.strict_origin_policy", true);
user_pref("network.lna.blocking", true);
user_pref("privacy.trackingprotection.enabled", true);
