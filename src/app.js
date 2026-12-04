"use strict";

const state = {
  auth: {
    has_saved_key: false,
    is_unlocked: false,
    masked_key: null,
    active_provider_id: "openrouter",
    active_provider_name: "OpenRouter",
    requires_key: true,
    portal_url: "https://openrouter.ai/keys",
    unlocked_providers: [],
  },
  counts: {
    active_entries: 0,
    archived_entries: 0,
    total_remembered_entries: 0,
    feeds: 0,
    queries: 0,
    rankings: 0,
  },
  settings: {
    ai_provider: "openrouter",
    provider_api_url: "https://openrouter.ai/api/alpha/decisions",
    provider_wire_format: "systemone",
    jev_model: "typesafe/jev-1.14",
    max_entries_per_feed: "25",
    custom_provider_name: "",
    custom_base_url: "",
    custom_portal_url: "",
  },
  exportTomlText: "",
  exportSuggestedFilename: "rss_ranking_config.toml",
  importFlow: null,
  providers: [],
  activeProvider: null,
  workspace: {
    app_version: "0.1.0",
    data_dir: "~/RSS-DecisionRanking4Science",
    backups_dir: "~/RSS-DecisionRanking4Science/backups",
    version_backups: [],
    skills_provisioned: true,
    files: [],
  },
  upgradeNoticeShown: false,
  feeds: [],
  queries: [],
  defaultRanking: {
    id: "default",
    is_default: true,
    name: "Default Ranking",
    use_all_queries: true,
    query_ids: [],
  },
  rankings: [],
  activeRankingId: "default",
  rankingSubsetExpanded: true,
  showAllScores: true,
  renamingRankingId: null,
  allActiveEntries: [],
  activeEntries: [],
  archivedEntries: [],
  testerEntries: [],
  feedStats: {
    active: {},
    archive: {},
  },
  journalFilters: {
    active: { mode: "all", selectedIds: new Set(), searchQuery: "" },
    archive: { mode: "all", selectedIds: new Set(), searchQuery: "" },
  },
  pendingEntryIds: new Set(),
  dirtyTabs: {
    ranked: false,
    archive: true,
    feeds: false,
    queries: false,
  },
  isUpdatingFeeds: false,
  hasTauriProgressEvents: false,
};

async function openExternalUrl(url) {
  const target = (url || "").trim();
  if (!target || (!target.startsWith("http://") && !target.startsWith("https://"))) {
    showToast("Please enter a valid http:// or https:// URL first.", "error");
    return;
  }
  if (getTauriInvoke()) {
    try {
      await apiFetch("/api/open-url", {
        method: "POST",
        body: JSON.stringify({ url: target }),
      });
      return;
    } catch (_e) {
      // Fallback below
    }
  }
  window.open(target, "_blank", "noopener,noreferrer");
}

function escapeHtml(value) {
  if (value === null || value === undefined) return "";
  return String(value)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

// WebKit2GTK on Linux passes <optgroup label>, <option> text, and native title="" tooltips
// into GTK Pango markup in popup menus/tooltips; replacing raw '&' prevents Gtk-WARNING spam.
function escapeGtkLabel(value) {
  if (value === null || value === undefined) return "";
  return escapeHtml(String(value).replace(/\s*&\s*/g, " and "));
}

function round4(value) {
  return Math.round(Number(value || 0) * 10000) / 10000 || 0;
}

function round1(value) {
  return Math.round(Number(value || 0) * 10) / 10 || 0;
}

function isTextQueryType(qtype) {
  return qtype === "text_author" || qtype === "text_title_abstract";
}

function formatQueryTypeShort(qtype) {
  if (qtype === "text_author") return "Author Text";
  if (qtype === "text_title_abstract") return "Title/Abstract";
  if (qtype === "score") return "Score";
  return "Yes/No";
}

function formatQueryTypeBadge(qtype) {
  if (qtype === "text_author") return "Author Text";
  if (qtype === "text_title_abstract") return "Title/Abstract Text";
  if (qtype === "score") return "Score (rubric)";
  return "Yes/No (noul)";
}

function showToast(message, type = "info") {
  const container = document.getElementById("toast-container");
  if (!container) return;
  const el = document.createElement("div");
  el.className = `toast ${type}`;
  el.textContent = message;
  container.appendChild(el);
  setTimeout(() => {
    el.remove();
  }, 4200);
}

const coalescedToastState = {
  archive: { el: null, count: 0, timer: null },
  unarchive: { el: null, count: 0, timer: null },
};

function showCoalescedEntryToast(kind, delta = 1) {
  const container = document.getElementById("toast-container");
  if (!container) return;
  const slot = coalescedToastState[kind];
  if (!slot) return;

  if (slot.el && slot.el.isConnected) {
    slot.count += delta;
  } else {
    slot.count = delta;
    const el = document.createElement("div");
    el.className = "toast info";
    container.appendChild(el);
    slot.el = el;
  }

  if (kind === "archive") {
    slot.el.textContent =
      slot.count === 1
        ? "Entry moved to Archive."
        : `${slot.count} entries moved to Archive.`;
  } else {
    const primaryName = state.defaultRanking?.name || "Default Ranking";
    slot.el.textContent =
      slot.count === 1
        ? `Entry restored to ${primaryName}.`
        : `${slot.count} entries restored to ${primaryName}.`;
  }

  if (slot.timer) clearTimeout(slot.timer);
  slot.timer = setTimeout(() => {
    if (slot.el) slot.el.remove();
    slot.el = null;
    slot.count = 0;
    slot.timer = null;
  }, 2600);
}

function debounce(fn, delayMs = 150) {
  let timer = null;
  return function (...args) {
    if (timer) clearTimeout(timer);
    timer = setTimeout(() => {
      timer = null;
      fn.apply(this, args);
    }, delayMs);
  };
}

function getTauriInvoke() {
  if (
    window.__TAURI_INTERNALS__ &&
    typeof window.__TAURI_INTERNALS__.invoke === "function"
  ) {
    return window.__TAURI_INTERNALS__.invoke;
  }
  if (
    window.__TAURI__ &&
    window.__TAURI__.core &&
    typeof window.__TAURI__.core.invoke === "function"
  ) {
    return window.__TAURI__.core.invoke;
  }
  return null;
}

async function apiFetch(path, options = {}) {
  const invoke = getTauriInvoke();
  const method = (options.method || "GET").toUpperCase();
  let bodyObj = null;
  if (options.body) {
    try {
      bodyObj = typeof options.body === "string" ? JSON.parse(options.body) : options.body;
    } catch (_e) {
      bodyObj = null;
    }
  }

  if (invoke) {
    try {
      return await invoke("api_dispatch", {
        method,
        path,
        body: bodyObj,
      });
    } catch (err) {
      const msg = typeof err === "string" ? err : (err && (err.message || err.detail)) || String(err);
      throw new Error(msg);
    }
  }

  // Fallback to loopback HTTP server (e.g. http://127.0.0.1:8765)
  const headers = { "Content-Type": "application/json", ...(options.headers || {}) };
  const response = await fetch(path, { ...options, headers });
  let data = null;
  try {
    data = await response.json();
  } catch (_err) {
    data = null;
  }
  if (!response.ok) {
    const detail = (data && (data.detail || data.message)) || `Request failed (${response.status})`;
    throw new Error(detail);
  }
  return data;
}

// --- Navigation Tabs ---

function getCurrentNavTabId() {
  const activePanel = document.querySelector(".tab-panel.active");
  return activePanel ? activePanel.id : "tab-ranked";
}

function syncNavHighlight() {
  const currentTabId = getCurrentNavTabId();
  const activeRanking = getActiveRanking();
  const activeRkKey =
    activeRanking && !activeRanking.is_default ? String(activeRanking.id) : "default";

  document.querySelectorAll(".nav-tab").forEach((btn) => {
    const isActive = btn.classList.contains("ranking-tab")
      ? currentTabId === "tab-ranked" && String(btn.dataset.rankingId || "default") === activeRkKey
      : btn.dataset.tab === currentTabId;
    btn.classList.toggle("active", isActive);
    if (isActive) {
      btn.setAttribute("aria-current", "page");
    } else {
      btn.removeAttribute("aria-current");
    }
  });

  const activeBadge = document.getElementById("nav-badge-active");
  if (activeBadge) {
    const isDefaultActive = currentTabId === "tab-ranked" && activeRkKey === "default";
    activeBadge.classList.toggle("badge-muted", !isDefaultActive);
  }
}

function switchTab(tabId) {
  document.querySelectorAll(".tab-panel").forEach((panel) => {
    panel.classList.toggle("active", panel.id === tabId);
  });
  if (tabId !== "tab-ranked") {
    const newRankingForm = document.getElementById("new-ranking-form");
    if (newRankingForm && !newRankingForm.classList.contains("hidden")) {
      newRankingForm.classList.add("hidden");
      document.getElementById("btn-toggle-new-ranking")?.setAttribute("aria-expanded", "false");
    }
  }
  syncNavHighlight();
}

// --- Header & Counts ---

function updateCountsUI(counts) {
  if (!counts) return;
  state.counts = { ...state.counts, ...counts };
  document.getElementById("stat-total-remembered").textContent = state.counts.total_remembered_entries;
  document.getElementById("stat-active-count").textContent = state.counts.active_entries;
  document.getElementById("stat-archived-count").textContent = state.counts.archived_entries;
  const navBadgeActive = document.getElementById("nav-badge-active");
  if (navBadgeActive) navBadgeActive.textContent = state.counts.active_entries;
  document.getElementById("nav-badge-archived").textContent = state.counts.archived_entries;
  document.getElementById("nav-badge-feeds").textContent = state.counts.feeds;
  document.getElementById("nav-badge-queries").textContent = state.counts.queries;
}

// --- AI Skills & Workspace Info Frame ---

function updateAppVersionAndBackupsUI(appVersion, upgradeReport) {
  const ver = String(appVersion || state.workspace.app_version || "0.1.0").replace(/^v/i, "");
  state.workspace.app_version = ver;

  const aboutBadge = document.getElementById("app-version-badge");
  const settingsBadge = document.getElementById("settings-version-badge");
  if (aboutBadge) aboutBadge.textContent = `v${ver} Tauri`;
  if (settingsBadge) settingsBadge.textContent = `v${ver}`;

  const backupsSummary = document.getElementById("version-backups-summary");
  if (backupsSummary) {
    const dir = state.workspace.data_dir || "~/RSS-DecisionRanking4Science";
    const backups = Array.isArray(state.workspace.version_backups)
      ? state.workspace.version_backups
      : [];
    if (backups.length > 0) {
      const names = backups
        .slice(0, 4)
        .map((b) => `<code>${escapeHtml(b.folder_name || "")}</code>`)
        .join(", ");
      backupsSummary.innerHTML = `Automatic version backups in <code>${escapeHtml(dir)}/backups/</code>: ${names} (DB + keys + TOML preserved).`;
    } else {
      backupsSummary.innerHTML = `Automatic upgrade protection active: previous DB, keys &amp; TOML rules are backed up to <code>${escapeHtml(dir)}/backups/v&lt;version&gt;/</code> before any new build upgrades.`;
    }
  }

  if (
    upgradeReport &&
    upgradeReport.upgraded &&
    upgradeReport.message &&
    !state.upgradeNoticeShown
  ) {
    state.upgradeNoticeShown = true;
    showToast(upgradeReport.message, "info");
  }
}

function updateWorkspaceUI(ws) {
  if (!ws) return;
  state.workspace = { ...state.workspace, ...ws };
  const dir = state.workspace.data_dir || "~/RSS-DecisionRanking4Science";
  const summaryPath = document.getElementById("info-summary-folder-path");
  const fullPath = document.getElementById("info-full-folder-path");
  const newFolderInput = document.getElementById("new-data-folder-input");
  const settingsDirInput = document.getElementById("setting-data-dir");
  const statusPill = document.getElementById("info-skills-status-pill");

  if (summaryPath) summaryPath.textContent = dir;
  if (fullPath) fullPath.textContent = dir;
  if (newFolderInput && !newFolderInput.value) newFolderInput.value = dir;
  if (settingsDirInput) settingsDirInput.value = dir;
  if (statusPill) {
    statusPill.textContent = state.workspace.skills_provisioned
      ? "✓ AI Skills Provisioned"
      : "⚠ Needs Re-sync";
  }
  updateAppVersionAndBackupsUI(ws.app_version, ws.upgrade_report);
}

async function loadWorkspaceInfo() {
  try {
    const data = await apiFetch("/api/workspace");
    updateWorkspaceUI(data);
  } catch (_err) {
    // Ignore if endpoint unavailable
  }
}

function initAiInfoFrame() {
  const frame = document.getElementById("ai-skills-info-frame");
  const toggleBtn = document.getElementById("btn-toggle-ai-info");
  const closeBtn = document.getElementById("btn-close-info-frame");
  const closeBtnTop = document.getElementById("btn-close-info-frame-top");
  if (!frame || !toggleBtn) return;

  function setFrameOpen(isOpen) {
    frame.classList.toggle("hidden", !isOpen);
    toggleBtn.setAttribute("aria-expanded", isOpen ? "true" : "false");
  }

  // Hidden by default; only appears when the header "AI Skills & Info" button is pressed
  setFrameOpen(false);

  toggleBtn.addEventListener("click", () => {
    const isCurrentlyOpen = !frame.classList.contains("hidden");
    setFrameOpen(!isCurrentlyOpen);
  });

  if (closeBtn) {
    closeBtn.addEventListener("click", () => setFrameOpen(false));
  }
  if (closeBtnTop) {
    closeBtnTop.addEventListener("click", () => setFrameOpen(false));
  }

  // Copy Folder Path
  const copyPathBtn = document.getElementById("btn-copy-folder-path");
  if (copyPathBtn) {
    copyPathBtn.addEventListener("click", async () => {
      const pathText = state.workspace.data_dir || "";
      try {
        await navigator.clipboard.writeText(pathText);
        showToast(`Copied folder path: ${pathText}`, "success");
      } catch (_err) {
        showToast(pathText, "info");
      }
    });
  }

  // Open Folder in OS File Manager
  async function openDataFolderInOS() {
    try {
      await apiFetch("/api/workspace/open", { method: "POST" });
      showToast("Opened Data & AI Skills Folder.", "info");
    } catch (err) {
      showToast(err.message, "error");
    }
  }

  const openFolderBtn = document.getElementById("btn-open-data-folder");
  if (openFolderBtn) openFolderBtn.addEventListener("click", openDataFolderInOS);

  const settingsOpenFolderBtn = document.getElementById("btn-settings-open-folder");
  if (settingsOpenFolderBtn) settingsOpenFolderBtn.addEventListener("click", openDataFolderInOS);

  // Re-sync AI Skills
  const resyncBtn = document.getElementById("btn-resync-skills");
  if (resyncBtn) {
    resyncBtn.addEventListener("click", async () => {
      try {
        const data = await apiFetch("/api/workspace/resync", { method: "POST" });
        updateWorkspaceUI(data);
        showToast("Re-synced AGENTS.md, .agents/skills/*, and ./rss-dr4s in Data Folder!", "success");
      } catch (err) {
        showToast(err.message, "error");
      }
    });
  }

  // Toggle Change Folder Form
  const changeFolderForm = document.getElementById("change-folder-form");
  const toggleChangeBtn = document.getElementById("btn-toggle-change-folder");
  const cancelChangeBtn = document.getElementById("btn-cancel-change-folder");

  if (toggleChangeBtn && changeFolderForm) {
    toggleChangeBtn.addEventListener("click", () => {
      document.getElementById("new-data-folder-input").value = state.workspace.data_dir || "";
      changeFolderForm.classList.toggle("hidden");
    });
  }
  if (cancelChangeBtn && changeFolderForm) {
    cancelChangeBtn.addEventListener("click", () => {
      changeFolderForm.classList.add("hidden");
    });
  }

  async function changeDataFolder(newDir) {
    if (!newDir) return;
    try {
      const data = await apiFetch("/api/workspace", {
        method: "PUT",
        body: JSON.stringify({ data_dir: newDir }),
      });
      updateWorkspaceUI(data);
      if (changeFolderForm) changeFolderForm.classList.add("hidden");
      state.activeRankingId = "default";
      state.renamingRankingId = null;
      await Promise.all([
        checkAuthStatus(false),
        loadSettings(),
        loadFeeds(),
        loadQueries(),
        loadRankings(),
      ]);
      await loadActiveEntries();
      showToast(`Switched Data & AI Skills Folder to ${data.data_dir}`, "success");
    } catch (err) {
      showToast(err.message, "error");
    }
  }

  if (changeFolderForm) {
    changeFolderForm.addEventListener("submit", async (e) => {
      e.preventDefault();
      const val = document.getElementById("new-data-folder-input").value.trim();
      await changeDataFolder(val);
    });
  }

  const settingsFolderForm = document.getElementById("settings-folder-form");
  if (settingsFolderForm) {
    settingsFolderForm.addEventListener("submit", async (e) => {
      e.preventDefault();
      const val = document.getElementById("setting-data-dir").value.trim();
      await changeDataFolder(val);
    });
  }

  // Copy prompt / command snippets
  document.body.addEventListener("click", async (e) => {
    const copyBtn = e.target.closest(".btn-copy-snippet");
    if (!copyBtn) return;
    const text = copyBtn.dataset.copy || "";
    try {
      await navigator.clipboard.writeText(text);
      showToast("Copied to clipboard!", "success");
    } catch (_err) {
      showToast(text, "info");
    }
  });
}

// --- Auth / Password Encryption Modal ---

function getSelectedRadioValue(name, fallback = "openrouter") {
  const checked = document.querySelector(`input[name="${name}"]:checked`);
  return checked ? checked.value : fallback;
}

function setSelectedRadioValue(name, value) {
  const radios = document.querySelectorAll(`input[name="${name}"]`);
  let matched = false;
  radios.forEach((r) => {
    const isMatch = r.value === value;
    r.checked = isMatch;
    if (isMatch) matched = true;
  });
  if (!matched && radios.length > 0) {
    radios[0].checked = true;
  }
}

function parseTagsInput(raw) {
  const seen = new Set();
  const out = [];
  for (const part of String(raw || "").split(",")) {
    const clean = part.trim();
    if (!clean) continue;
    const lower = clean.toLowerCase();
    if (!seen.has(lower)) {
      seen.add(lower);
      out.push(clean);
    }
  }
  return out;
}

function formatTagsInput(tags) {
  return Array.isArray(tags) ? tags.join(", ") : "";
}

function findProviderSpec(providerId) {
  return (
    state.providers.find((p) => p.id === providerId) ||
    state.providers[0] || {
      id: "openrouter",
      name: "OpenRouter (TypeSafe Jev)",
      api_url: "https://openrouter.ai/api/alpha/decisions",
      portal_url: "https://openrouter.ai/keys",
      default_model: "typesafe/jev-1.14",
      recommended_models: ["typesafe/jev-1.14", "typesafe/jev-1.13", "typesafe/jev-router"],
      requires_key: true,
      description: "Official OpenRouter Decisions API for TypeSafe Jev models.",
    }
  );
}

function getResolvedPortalUrl(providerId) {
  if (providerId === "custom") {
    return (
      state.settings.custom_portal_url ||
      (state.auth && state.auth.portal_url) ||
      ""
    ).trim();
  }
  const customOverride = (state.settings.custom_portal_url || "").trim();
  if (customOverride) return customOverride;
  const spec = findProviderSpec(providerId || state.settings.ai_provider || "openrouter");
  return (spec.portal_url || "").trim();
}

function syncSetupModalProvider(providerId, applyPresetDefaults = false) {
  const spec = findProviderSpec(providerId);
  const selectEl = document.getElementById("setup-provider-select");
  if (selectEl && selectEl.value !== spec.id) {
    selectEl.value = spec.id;
  }

  const customBox = document.getElementById("setup-custom-provider-box");
  if (customBox) {
    customBox.classList.toggle("hidden", spec.id !== "custom");
  }

  const apiUrlInp = document.getElementById("setup-provider-api-url");
  const modelInp = document.getElementById("setup-jev-model");
  if (applyPresetDefaults) {
    if (apiUrlInp && spec.id !== "custom") {
      apiUrlInp.value = spec.api_url;
    }
    if (modelInp) {
      modelInp.value = spec.default_model;
    }
    populateModelDatalist(spec.recommended_models || []);
  }

  const keyInput = document.getElementById("setup-apikey-input");
  const keyLabel = document.getElementById("setup-apikey-label-text");
  if (keyInput) {
    keyInput.required = spec.requires_key !== false;
    keyInput.placeholder =
      spec.requires_key === false
        ? "Optional for local/custom endpoint (leave blank if none)"
        : `Paste your ${spec.name} API key...`;
  }
  if (keyLabel) {
    keyLabel.textContent =
      spec.requires_key === false
        ? `${spec.name} API Key (Optional)`
        : `${spec.name} API Key`;
  }
  const portalBtn = document.getElementById("btn-auth-open-portal");
  if (portalBtn) {
    const label = spec.id === "custom" ? "Open Provider Link" : `Get ${spec.name.split(" (")[0]} Key`;
    portalBtn.textContent = `🔗 ${label} ↗`;
  }
}

function updateAuthUI() {
  const dot = document.getElementById("auth-status-dot");
  const txt = document.getElementById("auth-status-text");
  const btn = document.getElementById("btn-open-auth");
  const headerPortalBtn = document.getElementById("btn-header-provider-link");
  const provName = state.auth.active_provider_name || "OpenRouter";

  if (headerPortalBtn) {
    const portalUrl = state.auth.portal_url || getResolvedPortalUrl(state.auth.active_provider_id);
    const rawTitle = portalUrl
      ? `Open ${provName} Portal / API Keys (${portalUrl})`
      : `Configure ${provName} link in Settings`;
    headerPortalBtn.title = rawTitle.replace(/\s*&\s*/g, " and ");
    headerPortalBtn.textContent = `🔗 ${provName}`;
  }

  if (state.auth.requires_key === false && !state.auth.masked_key) {
    dot.className = "status-dot unlocked";
    txt.textContent = `${provName} (Local — No Key Required)`;
    btn.textContent = "Provider / Keys";
  } else if (state.auth.is_unlocked) {
    dot.className = "status-dot unlocked";
    txt.textContent = `${provName}: Unlocked (${state.auth.masked_key || "RAM"})`;
    btn.textContent = "Lock / Keys";
  } else if (state.auth.has_saved_key) {
    dot.className = "status-dot locked";
    txt.textContent = `${provName}: Key Locked`;
    btn.textContent = "Unlock Key";
  } else {
    dot.className = "status-dot locked";
    txt.textContent = `${provName}: No Key Set`;
    btn.textContent = "Set API Key";
  }
}

function setUnlockError(message = "") {
  const input = document.getElementById("unlock-password-input");
  const banner = document.getElementById("unlock-password-error");
  const textEl = document.getElementById("unlock-password-error-text");
  if (!banner) return;

  if (message) {
    if (textEl) textEl.textContent = message;
    banner.classList.remove("hidden");
    if (input) {
      input.setAttribute("aria-invalid", "true");
      input.setAttribute("aria-describedby", "unlock-password-error");
    }
  } else {
    banner.classList.add("hidden");
    if (input) {
      input.setAttribute("aria-invalid", "false");
      input.removeAttribute("aria-describedby");
    }
  }
}

function setSetupAuthError(message = "") {
  const banner = document.getElementById("setup-auth-error");
  const textEl = document.getElementById("setup-auth-error-text");
  if (!banner) return;

  if (message) {
    if (textEl) textEl.textContent = message;
    banner.classList.remove("hidden");
  } else {
    if (textEl) textEl.textContent = "";
    banner.classList.add("hidden");
  }
}

const passwordPeekTimers = new WeakMap();

function maskPasswordInput(input, btn) {
  if (!input || !btn) return;
  const timer = passwordPeekTimers.get(input);
  if (timer) {
    clearTimeout(timer);
    passwordPeekTimers.delete(input);
  }
  input.type = "password";
  btn.setAttribute("aria-pressed", "false");
  btn.setAttribute("aria-label", "Show password briefly");
}

function maskAllPeekPasswords() {
  document.querySelectorAll(".btn-password-peek").forEach((btn) => {
    const input = document.getElementById(btn.dataset.peekTarget || "");
    maskPasswordInput(input, btn);
  });
}

function initBriefPasswordPeek(durationMs = 1500) {
  document.querySelectorAll(".btn-password-peek").forEach((btn) => {
    btn.addEventListener("click", () => {
      const input = document.getElementById(btn.dataset.peekTarget || "");
      if (!input) return;

      if (input.type === "text") {
        maskPasswordInput(input, btn);
        return;
      }

      const prevTimer = passwordPeekTimers.get(input);
      if (prevTimer) clearTimeout(prevTimer);

      input.type = "text";
      btn.setAttribute("aria-pressed", "true");
      btn.setAttribute("aria-label", "Hide password");

      const timer = setTimeout(() => {
        maskPasswordInput(input, btn);
      }, durationMs);
      passwordPeekTimers.set(input, timer);
    });
  });
}

function openAuthModal(forceSetup = false) {
  const dialog = document.getElementById("auth-dialog");
  const unlockForm = document.getElementById("auth-unlock-form");
  const setupForm = document.getElementById("auth-setup-form");
  const unlockedPanel = document.getElementById("auth-unlocked-panel");
  const backBtn = document.getElementById("btn-back-to-unlock");

  setUnlockError("");
  setSetupAuthError("");
  maskAllPeekPasswords();

  unlockForm.classList.add("hidden");
  setupForm.classList.add("hidden");
  unlockedPanel.classList.add("hidden");

  const provName = state.auth.active_provider_name || "AI Provider";
  const activeProvId = state.auth.active_provider_id || state.settings.ai_provider || "openrouter";

  if (state.auth.is_unlocked && !forceSetup) {
    document.getElementById("auth-modal-title").textContent = `${provName} — Ready & Active`;
    const activeLabel = document.getElementById("unlocked-active-provider-label");
    if (activeLabel) activeLabel.textContent = provName;
    document.getElementById("unlocked-masked-key").textContent =
      state.auth.masked_key || (state.auth.requires_key === false ? "Local (No Key Needed)" : "Active");
    const unlockedList = document.getElementById("unlocked-providers-list-info");
    if (unlockedList) {
      const list = state.auth.unlocked_providers || [];
      unlockedList.textContent =
        list.length > 0 ? `Unlocked provider keys in memory: ${list.join(", ")}` : "";
    }
    unlockedPanel.classList.remove("hidden");
  } else if (state.auth.has_saved_key && !forceSetup) {
    document.getElementById("auth-modal-title").textContent = `Unlock Encrypted API Keys (${provName})`;
    document.getElementById("unlock-password-input").value = "";
    unlockForm.classList.remove("hidden");
  } else {
    document.getElementById("auth-modal-title").textContent = "Configure Decision Endpoint, Model & API Key";
    document.getElementById("setup-apikey-input").value = "";
    document.getElementById("setup-password-input").value = "";
    const apiUrlInp = document.getElementById("setup-provider-api-url");
    const modelInp = document.getElementById("setup-jev-model");
    const customNameInp = document.getElementById("setup-custom-name");
    const customPortalInp = document.getElementById("setup-custom-portal-url");
    const spec = findProviderSpec(activeProvId);
    if (apiUrlInp) {
      apiUrlInp.value =
        (state.activeProvider && state.activeProvider.api_url) ||
        state.settings.provider_api_url ||
        spec.api_url;
    }
    if (modelInp) {
      modelInp.value =
        (state.activeProvider && state.activeProvider.model) ||
        state.settings.jev_model ||
        spec.default_model;
    }
    if (customNameInp) customNameInp.value = state.settings.custom_provider_name || "";
    if (customPortalInp) customPortalInp.value = state.settings.custom_portal_url || "";
    syncSetupModalProvider(activeProvId, false);
    backBtn.classList.toggle("hidden", !state.auth.has_saved_key);
    setupForm.classList.remove("hidden");
  }

  if (!dialog.open) {
    dialog.showModal();
  }
  if (!unlockForm.classList.contains("hidden")) {
    document.getElementById("unlock-password-input")?.focus();
  } else if (!setupForm.classList.contains("hidden")) {
    document.getElementById("setup-apikey-input")?.focus();
  }
}

async function checkAuthStatus(promptIfLocked = false) {
  const data = await apiFetch("/api/auth/status");
  state.auth = { ...state.auth, ...data };
  updateAuthUI();
  if (promptIfLocked && !state.auth.is_unlocked && state.auth.requires_key !== false) {
    openAuthModal(false);
  }
}

// --- Multi-Ranking Tabs & On-the-Fly Subset Projection ---

function getEffectiveDefaultRanking() {
  const base = state.defaultRanking || {
    id: "default",
    is_default: true,
    name: "Default Ranking",
    use_all_queries: true,
    query_ids: [],
  };
  const useAll = Boolean(base.use_all_queries);
  const queryIds = useAll
    ? state.queries.map((q) => Number(q.id))
    : Array.isArray(base.query_ids)
      ? base.query_ids.map((id) => Number(id))
      : [];
  return {
    ...base,
    id: "default",
    is_default: true,
    name: base.name || "Default Ranking",
    use_all_queries: useAll,
    query_ids: queryIds,
  };
}

function getActiveRanking() {
  if (
    !state.activeRankingId ||
    state.activeRankingId === "default" ||
    state.activeRankingId === "all"
  ) {
    state.activeRankingId = "default";
    return getEffectiveDefaultRanking();
  }
  const targetId = Number(state.activeRankingId);
  const found = state.rankings.find((r) => Number(r.id) === targetId) || null;
  if (!found) {
    state.activeRankingId = "default";
    return getEffectiveDefaultRanking();
  }
  return found;
}

function formatRankingSubtitleText(rk, selectedCount, totalCount) {
  if (rk && rk.is_default && rk.use_all_queries) {
    return `All ${totalCount} ${totalCount === 1 ? "query" : "queries"} included (auto-includes new queries) — scores & order update on the fly`;
  }
  return `${selectedCount} of ${totalCount} ${totalCount === 1 ? "query" : "queries"} in subset — scores & order update on the fly`;
}

function projectEntryForRanking(rawEntry, allowedSet) {
  const allScores = Array.isArray(rawEntry.all_query_scores)
    ? rawEntry.all_query_scores
    : Array.isArray(rawEntry.query_scores)
      ? rawEntry.query_scores
      : [];

  const escores =
    allowedSet === null
      ? allScores
      : allScores.filter((qs) => allowedSet.has(Number(qs.query_id)));

  let weightedSum = 0;
  let entryPosWeight = 0;
  let entryAbsWeight = 0;

  for (const item of escores) {
    if (!item.enabled) continue;
    const w = Number(item.weight || 0);
    weightedSum += Number(item.weighted_contribution || 0);
    if (w > 0) entryPosWeight += w;
    entryAbsWeight += Math.abs(w);
  }

  const denomWeight = entryPosWeight > 0 ? entryPosWeight : entryAbsWeight;
  const relevancePct = denomWeight > 0 ? (weightedSum / denomWeight) * 100 : 0;
  const isScored = escores.length > 0;

  return {
    ...rawEntry,
    all_query_scores: allScores,
    query_scores: escores,
    weighted_score: round4(weightedSum),
    max_possible_score: round4(entryPosWeight),
    relevance_pct: round1(relevancePct),
    is_scored: isScored,
  };
}

function compareProjectedEntries(a, b) {
  const aScored = a.is_scored ? 1 : 0;
  const bScored = b.is_scored ? 1 : 0;
  if (bScored !== aScored) return bScored - aScored;

  const aW = Number(a.weighted_score || 0);
  const bW = Number(b.weighted_score || 0);
  if (bW !== aW) return bW - aW;

  const aPub = String(a.published_at || "");
  const bPub = String(b.published_at || "");
  if (bPub !== aPub) return bPub < aPub ? -1 : 1;

  return Number(b.id || 0) - Number(a.id || 0);
}

function computeFeedStatsFromEntriesJS(entries) {
  const stats = {};
  for (const e of entries) {
    if (e.feed_id === null || e.feed_id === undefined) continue;
    const key = String(Number(e.feed_id));
    if (!stats[key]) {
      stats[key] = { total: 0, scored_pcts: [] };
    }
    stats[key].total += 1;
    if (e.is_scored) {
      stats[key].scored_pcts.push(Number(e.relevance_pct || 0));
    }
  }
  return stats;
}

function renderRankingQueryChips(selectedSet, idPrefix) {
  if (state.queries.length === 0) {
    return `<div class="muted-label">No queries configured yet — open <strong>Queries &amp; Tester</strong> to create Text or Decision queries.</div>`;
  }
  return state.queries
    .map((q) => {
      const qid = Number(q.id);
      const isSelected = selectedSet.has(qid);
      const wNum = Number(q.weight || 0);
      const wStr = `${wNum > 0 ? "+" : ""}${wNum}`;
      const disabledNote = q.enabled ? "" : " (disabled globally)";
      const tooltip = `${q.name} (${formatQueryTypeBadge(q.query_type)}, w=${wStr})${disabledNote}: ${q.instructions || ""}`;
      return `
        <label
          class="ranking-query-chip ${isSelected ? "is-selected" : ""} ${!q.enabled ? "is-disabled" : ""}"
          for="${idPrefix}-${qid}"
          title="${escapeGtkLabel(tooltip)}"
        >
          <input
            type="checkbox"
            id="${idPrefix}-${qid}"
            class="checkbox-custom ranking-query-cb"
            value="${qid}"
            ${isSelected ? "checked" : ""}
          />
          <span class="chip-name">${escapeHtml(q.name)}</span>
          <span class="chip-meta${wNum < 0 ? " penalty" : ""}">${escapeHtml(formatQueryTypeShort(q.query_type))} · ${escapeHtml(wStr)}</span>
        </label>
      `;
    })
    .join("");
}

function renderNewRankingQueriesGrid(defaultSelectEnabled = false) {
  const grid = document.getElementById("new-ranking-queries-grid");
  if (!grid) return;
  let selectedSet;
  if (defaultSelectEnabled) {
    selectedSet = new Set(
      state.queries.filter((q) => q.enabled).map((q) => Number(q.id))
    );
  } else {
    selectedSet = new Set(
      Array.from(grid.querySelectorAll(".ranking-query-cb:checked")).map((cb) =>
        Number(cb.value)
      )
    );
  }
  grid.innerHTML = renderRankingQueryChips(selectedSet, "new-rk-q");
}

function renderRankingTabsAndPanel() {
  const tabsList = document.getElementById("ranking-tabs-list");
  const panel = document.getElementById("active-ranking-panel");
  if (!tabsList) return;

  const prevActiveEl = document.activeElement;
  const focusWasInTabs = Boolean(prevActiveEl && tabsList.contains(prevActiveEl));
  const focusInPanelId =
    panel && prevActiveEl && panel.contains(prevActiveEl) && prevActiveEl.id
      ? prevActiveEl.id
      : null;
  const prevRenameInput = document.getElementById("rename-ranking-input");
  const prevRenameDraft =
    prevRenameInput && panel && panel.contains(prevRenameInput)
      ? {
          rankingId: prevRenameInput.closest("#rename-ranking-inline-form")?.dataset?.id || null,
          value: prevRenameInput.value,
          selStart: prevRenameInput.selectionStart,
          selEnd: prevRenameInput.selectionEnd,
        }
      : null;

  const isRankedView = getCurrentNavTabId() === "tab-ranked";
  const activeRanking = getActiveRanking();
  const defRk = getEffectiveDefaultRanking();
  const isDefaultActive = Boolean(activeRanking.is_default);
  const activeTabKey = isDefaultActive ? "default" : String(activeRanking.id);
  const validQueryIds = new Set(state.queries.map((q) => Number(q.id)));
  const enabledCount = state.queries.filter((q) => q.enabled).length;
  const activeEntriesCount = Number(state.counts.active_entries || 0);
  const defSelectedCount = Array.isArray(defRk.query_ids)
    ? defRk.query_ids.filter((id) => validQueryIds.has(Number(id))).length
    : 0;
  const defTabTitle = defRk.use_all_queries
    ? `${defRk.name} (all ${enabledCount} enabled queries active)`
    : `${defRk.name} (${defSelectedCount} of ${state.queries.length} queries in subset)`;

  const defaultTabHtml = `
    <button
      type="button"
      class="nav-tab ranking-tab ${isRankedView && isDefaultActive ? "active" : ""}"
      ${isRankedView && isDefaultActive ? 'aria-current="page"' : ""}
      data-tab="tab-ranked"
      data-ranking-id="default"
      title="${escapeGtkLabel(defTabTitle)}"
    >
      ${escapeHtml(defRk.name)} <span class="badge ${isRankedView && isDefaultActive ? "" : "badge-muted"}" id="nav-badge-active">${activeEntriesCount}</span>
    </button>
  `;

  const customTabsHtml = state.rankings
    .map((rk) => {
      const isAct = !isDefaultActive && Number(activeRanking.id) === Number(rk.id);
      const validSubsetCount = Array.isArray(rk.query_ids)
        ? rk.query_ids.filter((id) => validQueryIds.has(Number(id))).length
        : 0;
      const tabTitle = `${rk.name} (${validSubsetCount} of ${state.queries.length} queries in subset)`;
      return `
        <button
          type="button"
          class="nav-tab ranking-tab ${isRankedView && isAct ? "active" : ""}"
          ${isRankedView && isAct ? 'aria-current="page"' : ""}
          data-tab="tab-ranked"
          data-ranking-id="${rk.id}"
          title="${escapeGtkLabel(tabTitle)}"
        >
          ${escapeHtml(rk.name)}
        </button>
      `;
    })
    .join("");

  tabsList.innerHTML = defaultTabHtml + customTabsHtml;
  if (focusWasInTabs) {
    const escapedId =
      typeof CSS !== "undefined" && typeof CSS.escape === "function"
        ? CSS.escape(activeTabKey)
        : activeTabKey;
    const nextTabBtn = tabsList.querySelector(`.ranking-tab[data-ranking-id="${escapedId}"]`);
    if (nextTabBtn) {
      nextTabBtn.focus();
      if (typeof nextTabBtn.scrollIntoView === "function") {
        nextTabBtn.scrollIntoView({ block: "nearest", inline: "nearest" });
      }
    }
  }

  const newForm = document.getElementById("new-ranking-form");
  if (newForm && !newForm.classList.contains("hidden")) {
    renderNewRankingQueriesGrid(false);
  }

  if (!panel) return;
  panel.classList.remove("hidden");

  const selectedIds = Array.isArray(activeRanking.query_ids)
    ? activeRanking.query_ids.map((id) => Number(id)).filter((id) => validQueryIds.has(id))
    : [];
  const selectedSet = new Set(selectedIds);
  const isRenaming =
    state.renamingRankingId !== null &&
    String(state.renamingRankingId) === String(activeRanking.id);
  const renameDraftVal =
    isRenaming &&
    prevRenameDraft &&
    String(prevRenameDraft.rankingId) === String(activeRanking.id)
      ? prevRenameDraft.value
      : activeRanking.name;

  const subtitleText = formatRankingSubtitleText(
    activeRanking,
    selectedSet.size,
    state.queries.length
  );
  const canDeleteTab = state.rankings.length > 0;
  const showResetDefault =
    isDefaultActive &&
    !canDeleteTab &&
    (activeRanking.name !== "Default Ranking" || !activeRanking.use_all_queries);

  const titleAreaHtml = isRenaming
    ? `
      <form id="rename-ranking-inline-form" class="ranking-rename-inline" data-id="${escapeHtml(String(activeRanking.id))}">
        <label for="rename-ranking-input" class="visually-hidden">Ranking tab name</label>
        <input
          type="text"
          id="rename-ranking-input"
          class="input input-sm"
          value="${escapeHtml(renameDraftVal)}"
          required
        />
        <button type="submit" class="btn btn-xs btn-primary">Save</button>
        <button type="button" class="btn btn-xs btn-ghost" id="btn-cancel-rename-ranking">Cancel</button>
      </form>
    `
    : `
      <div class="ranking-config-title-wrap">
        <strong class="ranking-title-editable" title="Double-click or click Rename to edit ranking name">${escapeHtml(activeRanking.name)}</strong>
        <span class="muted-label">${escapeHtml(subtitleText)}</span>
      </div>
    `;

  panel.innerHTML = `
    <div class="ranking-config-top">
      ${titleAreaHtml}
      <div class="ranking-quick-btns">
        <button type="button" class="btn btn-xs btn-ghost" id="btn-active-ranking-select-all">Select all</button>
        <button type="button" class="btn btn-xs btn-ghost" id="btn-active-ranking-select-none">Clear</button>
        <button type="button" class="btn btn-xs btn-ghost" id="btn-toggle-ranking-subset">
          ${state.rankingSubsetExpanded ? "Hide Queries ▲" : "Choose Queries ▼"}
        </button>
        ${!isRenaming ? `<button type="button" class="btn btn-xs btn-secondary" id="btn-start-rename-ranking">Rename</button>` : ""}
        ${showResetDefault ? `<button type="button" class="btn btn-xs btn-outline" id="btn-reset-default-ranking" title="Restore name to Default Ranking and include all queries">Reset Default</button>` : ""}
        ${canDeleteTab ? `<button type="button" class="btn btn-xs btn-danger" id="btn-delete-active-ranking">Delete Tab</button>` : ""}
      </div>
    </div>
    ${
      state.rankingSubsetExpanded
        ? `<div class="ranking-queries-grid" id="active-ranking-queries-grid" style="margin-top: 0.65rem;">
            ${renderRankingQueryChips(selectedSet, "active-rk-q")}
          </div>`
        : ""
    }
  `;

  if (focusInPanelId) {
    const restoredEl = document.getElementById(focusInPanelId);
    if (restoredEl && panel.contains(restoredEl)) {
      restoredEl.focus();
      if (
        restoredEl.id === "rename-ranking-input" &&
        prevRenameDraft &&
        typeof prevRenameDraft.selStart === "number" &&
        typeof restoredEl.setSelectionRange === "function"
      ) {
        try {
          restoredEl.setSelectionRange(prevRenameDraft.selStart, prevRenameDraft.selEnd);
        } catch (_e) {
          // Ignore selection errors
        }
      }
    }
  }
}

let activeEntriesReqSeq = 0;
let archiveEntriesReqSeq = 0;
let activeFeedStatsReqSeq = 0;
const rankingMutationState = new Map();

async function loadRankings() {
  const prevDefault = state.defaultRanking ? { ...state.defaultRanking } : null;
  const prevById = new Map(state.rankings.map((r) => [String(Number(r.id)), r]));
  const data = await apiFetch("/api/rankings");

  if (data && data.default_ranking && typeof data.default_ranking === "object") {
    const defSlot = rankingMutationState.get("default");
    if (defSlot && defSlot.inFlight && prevDefault) {
      state.defaultRanking = {
        ...data.default_ranking,
        id: "default",
        is_default: true,
        use_all_queries: Boolean(prevDefault.use_all_queries),
        query_ids: Array.isArray(prevDefault.query_ids) ? [...prevDefault.query_ids] : [],
      };
    } else {
      state.defaultRanking = {
        ...data.default_ranking,
        id: "default",
        is_default: true,
      };
    }
  }

  const fetched = Array.isArray(data.rankings) ? data.rankings : [];
  state.rankings = fetched.map((r) => {
    const rkKey = String(Number(r.id));
    const slot = rankingMutationState.get(rkKey);
    const localPrev = prevById.get(rkKey);
    if (slot && slot.inFlight && localPrev && Array.isArray(localPrev.query_ids)) {
      return { ...r, query_ids: [...localPrev.query_ids] };
    }
    return r;
  });
  state.counts.rankings = state.rankings.length;
  getActiveRanking();
  renderRankingTabsAndPanel();
}

function syncActiveRankingSubsetUIInPlace(rankingId) {
  const isDefault = String(rankingId) === "default";
  const rkKey = isDefault ? "default" : String(Number(rankingId));
  const rk = isDefault
    ? getEffectiveDefaultRanking()
    : state.rankings.find((r) => Number(r.id) === Number(rankingId));
  if (!rk) return;
  const validQueryIds = new Set(state.queries.map((q) => Number(q.id)));
  const selectedSet = new Set(
    Array.isArray(rk.query_ids)
      ? rk.query_ids.map((id) => Number(id)).filter((id) => validQueryIds.has(id))
      : []
  );

  const tabBtnEl = document.querySelector(
    `#ranking-tabs-list .ranking-tab[data-ranking-id="${rkKey}"]`
  );
  if (tabBtnEl) {
    const enabledCount = state.queries.filter((q) => q.enabled).length;
    const rawTitle =
      isDefault && rk.use_all_queries
        ? `${rk.name} (all ${enabledCount} enabled queries active)`
        : `${rk.name} (${selectedSet.size} of ${state.queries.length} queries in subset)`;
    tabBtnEl.title = rawTitle.replace(/\s*&\s*/g, " and ");
  }

  const currentActive = getActiveRanking();
  const currentKey = currentActive.is_default ? "default" : String(Number(currentActive.id));
  if (currentKey === rkKey) {
    const subtitleEl = document.querySelector(
      "#active-ranking-panel .ranking-config-title-wrap .muted-label"
    );
    if (subtitleEl) {
      subtitleEl.textContent = formatRankingSubtitleText(
        rk,
        selectedSet.size,
        state.queries.length
      );
    }
    const grid = document.getElementById("active-ranking-queries-grid");
    if (grid) {
      grid.querySelectorAll(".ranking-query-cb").forEach((cb) => {
        const isSel = selectedSet.has(Number(cb.value));
        if (cb.checked !== isSel) {
          cb.checked = isSel;
        }
        cb.closest(".ranking-query-chip")?.classList.toggle("is-selected", isSel);
      });
    }
  }
}

function recalculateAndRenderActiveRanking({ refreshRemoteStatsIfFiltered = false } = {}) {
  const activeRanking = getActiveRanking();
  const isAllQueries = Boolean(activeRanking.is_default && activeRanking.use_all_queries);
  const allowedSet = isAllQueries
    ? null
    : new Set((activeRanking.query_ids || []).map((id) => Number(id)));

  const projected = state.allActiveEntries.map((raw) =>
    projectEntryForRanking(raw, allowedSet)
  );
  projected.sort(compareProjectedEntries);
  state.activeEntries = projected;

  const search = (document.getElementById("active-search-input")?.value || "").trim();
  const feedIdsParam = getJournalFilterQueryParam("active");
  if (!search && feedIdsParam === null) {
    activeFeedStatsReqSeq += 1;
    state.feedStats.active = computeFeedStatsFromEntriesJS(projected);
    const cfg = getJournalFilterConfig("active");
    syncJournalFilterSummaryUI("active");
    if (cfg.panel && !cfg.panel.classList.contains("hidden")) {
      renderJournalFilterOptions("active");
    }
  } else if (refreshRemoteStatsIfFiltered) {
    const reqSeq = ++activeFeedStatsReqSeq;
    const params = new URLSearchParams({ status: "active" });
    if (search) params.set("search", search);
    if (feedIdsParam !== null) params.set("feed_ids", feedIdsParam);
    if (isAllQueries) {
      params.set("ranking_id", "all");
    } else {
      const qids = Array.isArray(activeRanking.query_ids) ? activeRanking.query_ids : [];
      params.set("query_ids", qids.length > 0 ? qids.join(",") : "none");
    }
    apiFetch(`/api/entries?${params.toString()}`)
      .then((res) => {
        if (reqSeq !== activeFeedStatsReqSeq) return;
        if (res && res.feed_stats) {
          state.feedStats.active = res.feed_stats;
          const cfg = getJournalFilterConfig("active");
          syncJournalFilterSummaryUI("active");
          if (cfg.panel && !cfg.panel.classList.contains("hidden")) {
            renderJournalFilterOptions("active");
          }
        }
      })
      .catch(() => {});
  }

  const container = document.getElementById("active-entries-list");
  if (!container) return;
  if (state.activeEntries.length === 0) {
    renderEntriesEmptyState("active");
    return;
  }
  container.innerHTML = state.activeEntries.map((e) => renderEntryCard(e, false)).join("");
}

async function persistActiveRankingQueryIds(
  rankingId,
  nextQueryIds,
  { useAllQueries = false } = {}
) {
  const isDefault = String(rankingId) === "default";
  const rkKey = isDefault ? "default" : String(Number(rankingId));

  if (isDefault) {
    state.defaultRanking = {
      ...state.defaultRanking,
      id: "default",
      is_default: true,
      use_all_queries: Boolean(useAllQueries),
      query_ids: [...nextQueryIds],
    };
  } else {
    const rk = state.rankings.find((r) => Number(r.id) === Number(rankingId));
    if (!rk) return;
    rk.query_ids = [...nextQueryIds];
  }

  syncActiveRankingSubsetUIInPlace(rkKey);
  if (isDefault && state.rankings.length === 0) {
    renderRankingTabsAndPanel();
  }
  recalculateAndRenderActiveRanking({ refreshRemoteStatsIfFiltered: true });

  let slot = rankingMutationState.get(rkKey);
  if (!slot) {
    slot = { seq: 0, inFlight: false };
    rankingMutationState.set(rkKey, slot);
  }
  slot.seq += 1;
  if (slot.inFlight) {
    return;
  }

  slot.inFlight = true;
  try {
    while (true) {
      const sentSeq = slot.seq;
      if (isDefault) {
        const curDef = state.defaultRanking;
        const payloadUseAll = Boolean(curDef?.use_all_queries);
        const payloadIds = Array.isArray(curDef?.query_ids) ? [...curDef.query_ids] : [];
        const res = await apiFetch("/api/rankings/default", {
          method: "PUT",
          body: JSON.stringify({
            query_ids: payloadIds,
            use_all_queries: payloadUseAll,
          }),
        });
        if (slot.seq === sentSeq) {
          if (res && res.ranking) {
            state.defaultRanking = {
              ...res.ranking,
              id: "default",
              is_default: true,
            };
            syncActiveRankingSubsetUIInPlace("default");
            if (state.rankings.length === 0) {
              renderRankingTabsAndPanel();
            }
          }
          break;
        }
      } else {
        const numId = Number(rankingId);
        const currentRk = state.rankings.find((r) => Number(r.id) === numId);
        if (!currentRk) break;
        const payloadIds = Array.isArray(currentRk.query_ids) ? [...currentRk.query_ids] : [];
        const res = await apiFetch(`/api/rankings/${numId}`, {
          method: "PUT",
          body: JSON.stringify({ query_ids: payloadIds }),
        });
        if (slot.seq === sentSeq) {
          if (res && res.ranking) {
            const idx = state.rankings.findIndex((r) => Number(r.id) === numId);
            if (idx !== -1 && Array.isArray(res.ranking.query_ids)) {
              state.rankings[idx] = {
                ...state.rankings[idx],
                query_ids: res.ranking.query_ids,
              };
              syncActiveRankingSubsetUIInPlace(rkKey);
            }
          }
          break;
        }
      }
    }
  } catch (err) {
    if (!isDefault && !state.rankings.some((r) => Number(r.id) === Number(rankingId))) {
      return;
    }
    showToast(err.message || "Failed to update ranking subset.", "error");
    await loadRankings();
    recalculateAndRenderActiveRanking({ refreshRemoteStatsIfFiltered: true });
  } finally {
    slot.inFlight = false;
  }
}

// --- Ranked & Archived Entries Rendering ---

function renderEntryCard(entry, isArchived = false) {
  const pct = Number(entry.relevance_pct || 0);
  const rawScore = Number(entry.weighted_score || 0);
  const maxScore = Number(entry.max_possible_score || 0);
  let badgeTier = "low";
  if (entry.is_scored && pct < 0) badgeTier = "penalty";
  else if (entry.is_scored && pct >= 70) badgeTier = "high";
  else if (entry.is_scored && pct >= 40) badgeTier = "med";

  const scores = entry.query_scores || [];
  const hasBreakdown = Boolean(entry.is_scored && scores.length > 0);
  const scoresOpen = Boolean(state.showAllScores);
  let unscoredNoticeHtml = "";
  let breakdownHtml = "";

  if (!hasBreakdown) {
    const activeRk = !isArchived ? getActiveRanking() : null;
    let emptyLabel = "Not yet evaluated";
    if (activeRk && Array.isArray(activeRk.query_ids) && activeRk.query_ids.length === 0) {
      emptyLabel = "No queries selected in this ranking tab — check queries above";
    } else if (activeRk && Array.isArray(entry.all_query_scores) && entry.all_query_scores.length > 0) {
      emptyLabel = "Not yet evaluated on the queries selected in this ranking tab";
    }
    unscoredNoticeHtml = `
      <div class="query-pills-row">
        <span class="query-score-pill"><em>${escapeHtml(emptyLabel)}</em></span>
      </div>
    `;
  } else {
    const rowsHtml = scores
      .map((qs) => {
        const norm = Number(qs.normalized_score || 0);
        const contribNum = Number(qs.weighted_contribution || 0);
        const contribStr = `${contribNum > 0 ? "+" : ""}${contribNum.toFixed(2)}`;
        const weightNum = Number(qs.weight || 0);
        const weightStr = `${weightNum > 0 ? "+" : ""}${weightNum}`;
        const isPenalty = weightNum < 0 && contribNum < -0.005;
        const isPositive = contribNum > 0.005 && weightNum > 0;

        let histBadge = "";
        if (qs.query_deleted_since_run) {
          histBadge = `<span class="hist-tag" title="This query was deleted after this paper was evaluated; showing snapshot from test run">deleted query snapshot</span>`;
        } else if (qs.query_modified_since_run) {
          histBadge = `<span class="hist-tag" title="This query was modified after this paper was evaluated; showing snapshot from test run">snapshot at test run</span>`;
        }

        const snapInstr = (qs.query_snapshot && qs.query_snapshot.instructions) || "";

        let outcomeHtml = "";
        if (isTextQueryType(qs.query_type)) {
          const isMatch = norm >= 0.5;
          const detailSuffix = String(qs.raw_outcome_text || "")
            .replace(/^Match\s*(?:—\s*)?/, "")
            .trim();
          outcomeHtml = `
            <span class="verdict-pill ${isMatch ? "yes" : "no"}">${isMatch ? "Match" : "No"}</span>
            <span class="outcome-detail">${
              isMatch
                ? `<strong>${escapeHtml(
                    detailSuffix ||
                      (qs.query_type === "text_author" ? "Author matched" : "Text matched")
                  )}</strong>`
                : `<span class="muted-label">${
                    qs.query_type === "text_author" ? "Author not matched" : "No text match"
                  }</span>`
            }</span>
          `;
        } else if (qs.query_type === "noul") {
          const isYes = norm >= 0.5;
          const confVal =
            qs.confidence !== null && qs.confidence !== undefined
              ? Number(qs.confidence) * 100
              : Math.max(norm, 1 - norm) * 100;
          outcomeHtml = `
            <span class="verdict-pill ${isYes ? "yes" : "no"}">${isYes ? "Yes" : "No"}</span>
            <span class="outcome-detail">
              <strong>${confVal.toFixed(1)}% confidence</strong>
              <span class="muted-label">(P(Yes) = ${(norm * 100).toFixed(1)}%)</span>
            </span>
          `;
        } else {
          const rawText = String(qs.raw_outcome_text || "").trim();
          const fracMatch = rawText.match(/^\s*([+-]?\d+(?:\.\d+)?)\s*\/\s*(\d+)\s*(.*)$/);
          let scorePillText = "";
          let restDetail = "";
          if (fracMatch) {
            const cleanScore = String(Number(Number(fracMatch[1]).toFixed(2)));
            scorePillText = `Score: ${cleanScore}/${fracMatch[2]}`;
            restDetail = fracMatch[3].trim();
          } else {
            const snapLevels = qs.query_snapshot?.criteria?.levels;
            if (Array.isArray(snapLevels) && snapLevels.length >= 2) {
              const k = snapLevels.length;
              const estRaw = 1 + norm * (k - 1);
              scorePillText = `Score: ${String(Number(estRaw.toFixed(2)))}/${k}`;
              restDetail = rawText;
            } else {
              scorePillText = `Score: ${(norm * 100).toFixed(0)}%`;
              restDetail = rawText;
            }
          }
          outcomeHtml = `
            <span class="verdict-pill score">${escapeHtml(scorePillText)}</span>
            ${restDetail ? `<span class="outcome-detail">${escapeHtml(restDetail)}</span>` : ""}
          `;
        }

        return `
          <tr class="${!qs.enabled ? "row-disabled" : ""}">
            <td class="col-query-name" title="${escapeGtkLabel(snapInstr)}">
              <strong>${escapeHtml(qs.query_name)}</strong>
              ${histBadge}
            </td>
            <td class="col-raw-outcome">${outcomeHtml}</td>
            <td class="col-weight"><code>${weightStr}</code></td>
            <td class="col-weighted-val ${isPenalty ? "val-penalty" : isPositive ? "val-positive" : ""}">
              <strong>${contribStr}</strong>
            </td>
          </tr>
        `;
      })
      .join("");

    breakdownHtml = `
      <div class="jev-breakdown-wrap${scoresOpen ? "" : " hidden"}">
        <table class="jev-breakdown-table">
          <thead>
            <tr>
              <th scope="col">Query</th>
              <th scope="col">Outcome &amp; Confidence</th>
              <th scope="col">Weight</th>
              <th scope="col">Weighted Value</th>
            </tr>
          </thead>
          <tbody>
            ${rowsHtml}
          </tbody>
        </table>
      </div>
    `;
  }

  const actionBtn = isArchived
    ? `<button type="button" class="btn btn-secondary entry-rail-action btn-unarchive-entry" data-id="${entry.id}" title="Restore this paper to Active Ranking">
        <svg class="entry-footer-icon" aria-hidden="true" viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round">
          <polyline points="9 14 4 9 9 4"></polyline>
          <path d="M20 20v-7a4 4 0 0 0-4-4H4"></path>
        </svg>
        <span>Unarchive</span>
      </button>`
    : `<button type="button" class="btn btn-outline entry-rail-action btn-archive-entry" data-id="${entry.id}" title="Move this paper to Archive">
        <svg class="entry-footer-icon" aria-hidden="true" viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round">
          <polyline points="21 8 21 21 3 21 3 8"></polyline>
          <rect x="1" y="3" width="22" height="5"></rect>
          <line x1="10" y1="12" x2="14" y2="12"></line>
        </svg>
        <span>Archive</span>
      </button>`;

  return `
    <article class="entry-card" data-entry-id="${entry.id}">
      <div class="entry-left-rail">
        <div class="score-badge-col ${badgeTier}" title="Weighted sum: ${rawScore.toFixed(2)} / ${maxScore.toFixed(2)}">
          <div class="score-pct">${entry.is_scored ? `${pct.toFixed(1)}%` : "—"}</div>
          <div class="score-raw">${entry.is_scored ? `${rawScore.toFixed(2)} / ${maxScore.toFixed(2)}` : "Unscored"}</div>
        </div>
        ${actionBtn}
      </div>

      <div class="entry-main">
        <div class="entry-meta-top">
          <span class="journal-pill">${escapeHtml(entry.journal_title || "Journal")}</span>
          ${entry.published_at ? `<span>• ${escapeHtml(entry.published_at)}</span>` : ""}
        </div>

        <h3 class="entry-title">
          ${
            entry.link
              ? `<a href="${escapeHtml(entry.link)}" class="external-article-link" target="_blank" rel="noopener noreferrer">${escapeHtml(entry.title)} ↗</a>`
              : escapeHtml(entry.title)
          }
        </h3>

        ${entry.authors ? `<div class="entry-authors">${escapeHtml(entry.authors)}</div>` : ""}

        ${unscoredNoticeHtml}

        ${
          hasBreakdown || entry.summary || entry.link
            ? `
          <div class="entry-footer-bar">
            ${
              hasBreakdown
                ? `<button type="button" class="btn btn-sm btn-outline entry-scores-toggle" aria-expanded="${scoresOpen ? "true" : "false"}">
                    <svg class="entry-footer-icon" aria-hidden="true" viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                      <line x1="4" y1="21" x2="4" y2="14"></line>
                      <line x1="4" y1="10" x2="4" y2="3"></line>
                      <line x1="12" y1="21" x2="12" y2="12"></line>
                      <line x1="12" y1="8" x2="12" y2="3"></line>
                      <line x1="20" y1="21" x2="20" y2="16"></line>
                      <line x1="20" y1="12" x2="20" y2="3"></line>
                      <line x1="1" y1="14" x2="7" y2="14"></line>
                      <line x1="9" y1="8" x2="15" y2="8"></line>
                      <line x1="17" y1="16" x2="23" y2="16"></line>
                    </svg>
                    <span class="entry-scores-toggle-label">${scoresOpen ? "Hide Scores" : "Show Scores"}</span>
                    <svg class="entry-toggle-chevron" aria-hidden="true" viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
                      <polyline points="9 18 15 12 9 6"></polyline>
                    </svg>
                  </button>`
                : ""
            }
            ${
              entry.summary
                ? `<button type="button" class="btn btn-sm btn-outline entry-abstract-toggle" aria-expanded="false">
                    <svg class="entry-footer-icon" aria-hidden="true" viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                      <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"></path>
                      <polyline points="14 2 14 8 20 8"></polyline>
                      <line x1="16" y1="13" x2="8" y2="13"></line>
                      <line x1="16" y1="17" x2="8" y2="17"></line>
                      <polyline points="10 9 9 9 8 9"></polyline>
                    </svg>
                    <span class="entry-abstract-toggle-label">Show Abstract</span>
                    <svg class="entry-abstract-chevron" aria-hidden="true" viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
                      <polyline points="9 18 15 12 9 6"></polyline>
                    </svg>
                  </button>`
                : ""
            }
            ${
              entry.link
                ? `<a href="${escapeHtml(entry.link)}" class="btn btn-sm btn-outline external-article-link entry-paper-link" target="_blank" rel="noopener noreferrer" title="${escapeHtml(entry.link)}">
                    <svg class="entry-footer-icon" aria-hidden="true" viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                      <path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"></path>
                      <polyline points="15 3 21 3 21 9"></polyline>
                      <line x1="10" y1="14" x2="21" y2="3"></line>
                    </svg>
                    <span>Open Paper</span>
                  </a>`
                : ""
            }
          </div>
          ${breakdownHtml}
          ${
            entry.summary
              ? `<div class="entry-abstract-text hidden">${escapeHtml(entry.summary)}</div>`
              : ""
          }
        `
            : ""
        }
      </div>

      <div class="entry-actions">
        <button type="button" class="btn btn-xs btn-ghost btn-send-to-tester" data-id="${entry.id}" data-archived="${isArchived ? "1" : "0"}">
          🔬 Test Query
        </button>
      </div>
    </article>
  `;
}

function getJournalFilterConfig(scope) {
  const isArchive = scope === "archive";
  return {
    scope,
    filterState: state.journalFilters[scope],
    wrapper: document.getElementById(isArchive ? "archive-journal-multiselect" : "active-journal-multiselect"),
    triggerBtn: document.getElementById(isArchive ? "archive-feed-filter-btn" : "active-feed-filter-btn"),
    labelEl: document.getElementById(isArchive ? "archive-feed-filter-label" : "active-feed-filter-label"),
    panel: document.getElementById(isArchive ? "archive-feed-filter-panel" : "active-feed-filter-panel"),
    masterCb: document.getElementById(isArchive ? "archive-feed-master-cb" : "active-feed-master-cb"),
    selectAllBtn: document.getElementById(isArchive ? "archive-feed-select-all" : "active-feed-select-all"),
    selectNoneBtn: document.getElementById(isArchive ? "archive-feed-select-none" : "active-feed-select-none"),
    searchInput: document.getElementById(isArchive ? "archive-feed-option-search" : "active-feed-option-search"),
    optionsList: document.getElementById(isArchive ? "archive-feed-options-list" : "active-feed-options-list"),
    reloadEntries: isArchive ? loadArchivedEntries : loadActiveEntries,
    countProp: isArchive ? "archived_entries" : "active_entries",
  };
}

function normalizeJournalFilterState(scope) {
  const filterState = state.journalFilters[scope];
  const validIds = new Set(state.feeds.map((f) => Number(f.id)));
  if (filterState.mode === "subset") {
    for (const id of Array.from(filterState.selectedIds)) {
      if (!validIds.has(id)) {
        filterState.selectedIds.delete(id);
      }
    }
    if (state.feeds.length > 0 && filterState.selectedIds.size === state.feeds.length) {
      filterState.mode = "all";
      filterState.selectedIds.clear();
    } else if (filterState.selectedIds.size === 0) {
      filterState.mode = "none";
    }
  }
}

function getJournalFilterQueryParam(scope) {
  const filterState = state.journalFilters[scope];
  if (filterState.mode === "all") return null;
  if (filterState.mode === "none" || filterState.selectedIds.size === 0) return "none";
  return Array.from(filterState.selectedIds).join(",");
}

function syncJournalFilterSummaryUI(scope) {
  const cfg = getJournalFilterConfig(scope);
  if (!cfg.labelEl || !cfg.masterCb) return;

  const total = state.feeds.length;
  const fs = cfg.filterState;

  let selectedCount = 0;
  if (fs.mode === "all") {
    selectedCount = total;
  } else if (fs.mode === "none") {
    selectedCount = 0;
  } else {
    selectedCount = fs.selectedIds.size;
  }

  // Update master checkbox checked & indeterminate state
  if (total === 0) {
    cfg.masterCb.checked = fs.mode !== "none";
    cfg.masterCb.indeterminate = false;
  } else if (selectedCount === total) {
    cfg.masterCb.checked = true;
    cfg.masterCb.indeterminate = false;
  } else if (selectedCount === 0) {
    cfg.masterCb.checked = false;
    cfg.masterCb.indeterminate = false;
  } else {
    cfg.masterCb.checked = false;
    cfg.masterCb.indeterminate = true;
  }

  // Update trigger button summary text and visual active indicator
  const isFiltered = total > 0 && selectedCount !== total;
  if (cfg.triggerBtn) {
    cfg.triggerBtn.classList.toggle("has-active-filter", isFiltered);
  }

  if (total === 0) {
    cfg.labelEl.textContent = "All Journals / Feeds";
  } else if (selectedCount === total) {
    cfg.labelEl.textContent = `All Journals (${total})`;
  } else if (selectedCount === 0) {
    cfg.labelEl.textContent = "No Journals Selected (0)";
  } else if (selectedCount === 1) {
    const onlyId = Array.from(fs.selectedIds)[0];
    const feed = state.feeds.find((f) => Number(f.id) === onlyId);
    cfg.labelEl.textContent = feed ? feed.title : `1 of ${total} Journals`;
  } else {
    cfg.labelEl.textContent = `${selectedCount} of ${total} Journals`;
  }
}

function getArchiveBelowThreshold() {
  const inp = document.getElementById("bulk-threshold-input");
  const val = Number(inp ? inp.value : 35);
  return Number.isFinite(val) ? val : 35;
}

function renderJournalFilterOptions(scope) {
  const cfg = getJournalFilterConfig(scope);
  if (!cfg.optionsList) return;

  normalizeJournalFilterState(scope);
  syncJournalFilterSummaryUI(scope);

  if (state.feeds.length === 0) {
    cfg.optionsList.innerHTML = `<div class="journal-multiselect-empty">No RSS feeds configured yet.</div>`;
    return;
  }

  const q = (cfg.filterState.searchQuery || "").trim().toLowerCase();
  const matchingFeeds = q
    ? state.feeds.filter(
        (f) =>
          String(f.title || "").toLowerCase().includes(q) ||
          String(f.category || "").toLowerCase().includes(q) ||
          (Array.isArray(f.tags) && f.tags.some((t) => String(t).toLowerCase().includes(q)))
      )
    : state.feeds;

  if (matchingFeeds.length === 0) {
    cfg.optionsList.innerHTML = `<div class="journal-multiselect-empty">No matching journals for "${escapeHtml(
      cfg.filterState.searchQuery
    )}".</div>`;
    return;
  }

  const thresh = getArchiveBelowThreshold();
  const scopeStats = state.feedStats[scope] || {};

  cfg.optionsList.innerHTML = matchingFeeds
    .map((f) => {
      const fid = Number(f.id);
      const isChecked =
        cfg.filterState.mode === "all" ||
        (cfg.filterState.mode === "subset" && cfg.filterState.selectedIds.has(fid));

      const statObj = scopeStats[String(fid)];
      const totalCount = statObj ? Number(statObj.total || 0) : Number(f[cfg.countProp] || 0);
      const scoredPcts = statObj && Array.isArray(statObj.scored_pcts) ? statObj.scored_pcts : [];
      const aboveCount = scoredPcts.filter((pct) => Number(pct) >= thresh).length;
      const countTitle = `${aboveCount} paper${aboveCount === 1 ? "" : "s"} at or above ${thresh}% threshold out of ${totalCount} total`;

      const cbId = `${scope}-journal-opt-${fid}`;
      return `
        <div class="journal-option-row ${isChecked ? "is-checked" : ""}" data-feed-id="${fid}">
          <input
            type="checkbox"
            id="${cbId}"
            class="checkbox-custom journal-option-cb"
            value="${fid}"
            ${isChecked ? "checked" : ""}
          />
          <label for="${cbId}" class="journal-option-label">
            <span class="journal-option-title">${escapeHtml(f.title)}</span>
            <span class="journal-option-meta">
              ${f.category ? `<span class="journal-option-cat">${escapeHtml(f.category)}</span>` : ""}
              <span class="journal-option-count ${aboveCount > 0 ? "has-above" : ""}" title="${escapeGtkLabel(countTitle)}"><strong class="count-above">${aboveCount}</strong><span class="count-sep">/</span><span class="count-total">${totalCount}</span></span>
            </span>
          </label>
          <button
            type="button"
            class="btn-journal-only"
            data-only-id="${fid}"
            aria-label="Select only ${escapeHtml(f.title)}"
            title="Select only this journal"
          >
            Only
          </button>
        </div>
      `;
    })
    .join("");
}

function closeAllJournalDropdowns(exceptScope = null) {
  ["active", "archive"].forEach((s) => {
    if (s === exceptScope) return;
    const cfg = getJournalFilterConfig(s);
    if (cfg.panel && !cfg.panel.classList.contains("hidden")) {
      cfg.panel.classList.add("hidden");
      cfg.triggerBtn?.setAttribute("aria-expanded", "false");
    }
  });
}

function initJournalMultiselect(scope) {
  const cfg = getJournalFilterConfig(scope);
  if (!cfg.wrapper || !cfg.triggerBtn || !cfg.panel) return;

  cfg.triggerBtn.addEventListener("click", () => {
    const isOpen = !cfg.panel.classList.contains("hidden");
    if (isOpen) {
      cfg.panel.classList.add("hidden");
      cfg.triggerBtn.setAttribute("aria-expanded", "false");
    } else {
      closeAllJournalDropdowns(scope);
      cfg.panel.classList.remove("hidden");
      cfg.triggerBtn.setAttribute("aria-expanded", "true");
      renderJournalFilterOptions(scope);
      cfg.searchInput?.focus();
    }
  });

  function selectAllJournals() {
    cfg.filterState.mode = "all";
    cfg.filterState.selectedIds.clear();
    renderJournalFilterOptions(scope);
    cfg.reloadEntries();
  }

  function selectNoneJournals() {
    cfg.filterState.mode = "none";
    cfg.filterState.selectedIds.clear();
    renderJournalFilterOptions(scope);
    cfg.reloadEntries();
  }

  cfg.selectAllBtn?.addEventListener("click", selectAllJournals);
  cfg.selectNoneBtn?.addEventListener("click", selectNoneJournals);

  cfg.masterCb?.addEventListener("change", () => {
    if (cfg.masterCb.checked) {
      selectAllJournals();
    } else {
      selectNoneJournals();
    }
  });

  cfg.searchInput?.addEventListener("input", () => {
    cfg.filterState.searchQuery = cfg.searchInput.value;
    renderJournalFilterOptions(scope);
  });

  cfg.optionsList?.addEventListener("change", (e) => {
    const cb = e.target.closest(".journal-option-cb");
    if (!cb) return;
    const fid = Number(cb.value);
    const allIds = state.feeds.map((f) => Number(f.id));

    if (cfg.filterState.mode === "all") {
      // Switching from 'all' to 'subset'
      cfg.filterState.selectedIds = new Set(allIds);
      cfg.filterState.mode = "subset";
    } else if (cfg.filterState.mode === "none") {
      cfg.filterState.selectedIds = new Set();
      cfg.filterState.mode = "subset";
    }

    if (cb.checked) {
      cfg.filterState.selectedIds.add(fid);
    } else {
      cfg.filterState.selectedIds.delete(fid);
    }

    normalizeJournalFilterState(scope);
    syncJournalFilterSummaryUI(scope);
    const row = cb.closest(".journal-option-row");
    if (row) row.classList.toggle("is-checked", cb.checked);
    cfg.reloadEntries();
  });

  cfg.optionsList?.addEventListener("click", (e) => {
    const onlyBtn = e.target.closest(".btn-journal-only");
    if (!onlyBtn) return;
    const fid = Number(onlyBtn.dataset.onlyId);
    if (state.feeds.length === 1) {
      cfg.filterState.mode = "all";
      cfg.filterState.selectedIds.clear();
    } else {
      cfg.filterState.mode = "subset";
      cfg.filterState.selectedIds = new Set([fid]);
    }
    renderJournalFilterOptions(scope);
    cfg.reloadEntries();
  });
}

function renderEntriesEmptyState(scope) {
  const isArchive = scope === "archive";
  const container = document.getElementById(
    isArchive ? "archived-entries-list" : "active-entries-list"
  );
  if (!container) return;
  const search = document
    .getElementById(isArchive ? "archive-search-input" : "active-search-input")
    .value.trim();
  const feedIdsParam = getJournalFilterQueryParam(scope);

  if (feedIdsParam === "none") {
    container.innerHTML = `
      <div class="empty-state">
        <h3>No Journals Selected</h3>
        <p>Open the journal selector above and check one or more journals (or click <strong>Select all</strong>) to ${
          isArchive ? "view archived" : "display active"
        } papers.</p>
      </div>
    `;
  } else if (feedIdsParam !== null || search) {
    container.innerHTML = `
      <div class="empty-state">
        <h3>No Matching ${isArchive ? "Archived" : "Active"} Entries</h3>
        <p>No ${
          isArchive ? "archived" : "active"
        } papers match your current search or selected journal filters.</p>
      </div>
    `;
  } else if (isArchive) {
    container.innerHTML = `
      <div class="empty-state">
        <h3>Archive is Empty</h3>
        <p>Papers you archive from your rankings appear here and are permanently remembered so they won't be re-scored on future updates.</p>
      </div>
    `;
  } else {
    container.innerHTML = `
      <div class="empty-state">
        <h3>No Active RSS Entries</h3>
        <p>Click <strong>"↻ Update Feeds (New Entries Only)"</strong> above to fetch your scientific journal feeds and rank new papers with your decision model.</p>
      </div>
    `;
  }
}

function adjustLocalFeedStatsForEntries(entries, fromScope) {
  if (!Array.isArray(entries) || entries.length === 0) return;
  const isFromActive = fromScope === "active";
  const scopeStats = state.feedStats[fromScope] || {};

  for (const entry of entries) {
    if (!entry || entry.feed_id === null || entry.feed_id === undefined) continue;
    const fidNum = Number(entry.feed_id);
    const fidKey = String(fidNum);

    const statObj = scopeStats[fidKey];
    if (statObj) {
      statObj.total = Math.max(0, Number(statObj.total || 0) - 1);
      if (entry.is_scored && Array.isArray(statObj.scored_pcts)) {
        const targetPct = Number(entry.relevance_pct || 0);
        const pctIdx = statObj.scored_pcts.findIndex(
          (p) => Math.abs(Number(p) - targetPct) < 0.05
        );
        if (pctIdx !== -1) {
          statObj.scored_pcts.splice(pctIdx, 1);
        }
      }
    }

    const feedItem = state.feeds.find((f) => Number(f.id) === fidNum);
    if (feedItem) {
      if (isFromActive) {
        feedItem.active_entries = Math.max(0, Number(feedItem.active_entries || 0) - 1);
        feedItem.archived_entries = Number(feedItem.archived_entries || 0) + 1;
      } else {
        feedItem.archived_entries = Math.max(0, Number(feedItem.archived_entries || 0) - 1);
        feedItem.active_entries = Number(feedItem.active_entries || 0) + 1;
      }
    }
  }

  syncJournalFilterSummaryUI(fromScope);
  const cfg = getJournalFilterConfig(fromScope);
  if (cfg.panel && !cfg.panel.classList.contains("hidden")) {
    renderJournalFilterOptions(fromScope);
  }
}

async function loadActiveEntries() {
  const reqSeq = ++activeEntriesReqSeq;
  const search = document.getElementById("active-search-input").value.trim();
  const feedIdsParam = getJournalFilterQueryParam("active");
  const activeRanking = getActiveRanking();
  const startedIsAll = Boolean(activeRanking.is_default && activeRanking.use_all_queries);
  const startedRankingSig = startedIsAll
    ? "default:all"
    : `${activeRanking.id}:${(activeRanking.query_ids || []).join(",")}`;
  const params = new URLSearchParams({ status: "active" });
  if (search) params.set("search", search);
  if (feedIdsParam !== null) params.set("feed_ids", feedIdsParam);
  params.set("ranking_id", String(activeRanking.id));

  const data = await apiFetch(`/api/entries?${params.toString()}`);
  if (reqSeq !== activeEntriesReqSeq) return;

  state.dirtyTabs.ranked = false;
  state.allActiveEntries = (data.entries || []).map((e) => ({
    ...e,
    all_query_scores: Array.isArray(e.all_query_scores)
      ? e.all_query_scores
      : Array.isArray(e.query_scores)
        ? e.query_scores
        : [],
  }));

  const currentRanking = getActiveRanking();
  const currentIsAll = Boolean(currentRanking.is_default && currentRanking.use_all_queries);
  const currentRankingSig = currentIsAll
    ? "default:all"
    : `${currentRanking.id}:${(currentRanking.query_ids || []).join(",")}`;
  const rankingChangedWhileLoading = startedRankingSig !== currentRankingSig;

  if (data.feed_stats && !rankingChangedWhileLoading) {
    state.feedStats.active = data.feed_stats;
    const cfg = getJournalFilterConfig("active");
    syncJournalFilterSummaryUI("active");
    if (cfg.panel && !cfg.panel.classList.contains("hidden")) {
      renderJournalFilterOptions("active");
    }
  }
  updateCountsUI(data.counts);
  if (data.app_version) {
    updateAppVersionAndBackupsUI(data.app_version, data.upgrade_report);
  }

  recalculateAndRenderActiveRanking({
    refreshRemoteStatsIfFiltered: rankingChangedWhileLoading,
  });
}

async function loadArchivedEntries() {
  const reqSeq = ++archiveEntriesReqSeq;
  const search = document.getElementById("archive-search-input").value.trim();
  const feedIdsParam = getJournalFilterQueryParam("archive");
  const params = new URLSearchParams({ status: "archived" });
  if (search) params.set("search", search);
  if (feedIdsParam !== null) params.set("feed_ids", feedIdsParam);

  const data = await apiFetch(`/api/entries?${params.toString()}`);
  if (reqSeq !== archiveEntriesReqSeq) return;

  state.dirtyTabs.archive = false;
  state.archivedEntries = data.entries || [];
  if (data.feed_stats) {
    state.feedStats.archive = data.feed_stats;
    const cfg = getJournalFilterConfig("archive");
    syncJournalFilterSummaryUI("archive");
    if (cfg.panel && !cfg.panel.classList.contains("hidden")) {
      renderJournalFilterOptions("archive");
    }
  }
  updateCountsUI(data.counts);
  if (data.app_version) {
    updateAppVersionAndBackupsUI(data.app_version, data.upgrade_report);
  }

  const container = document.getElementById("archived-entries-list");
  if (state.archivedEntries.length === 0) {
    renderEntriesEmptyState("archive");
    return;
  }
  container.innerHTML = state.archivedEntries.map((e) => renderEntryCard(e, true)).join("");
}

// --- Expandable RSS Feeds List + Live Preview ---

function populateFeedDropdowns() {
  const testerFeedSelect = document.getElementById("tester-feed-select");
  const currentTesterVal = testerFeedSelect ? testerFeedSelect.value : "";

  const optionsHtml = state.feeds
    .map((f) => `<option value="${f.id}">${escapeGtkLabel(f.title)}</option>`)
    .join("");

  if (testerFeedSelect) {
    testerFeedSelect.innerHTML = state.feeds.length
      ? optionsHtml
      : `<option value="">No RSS feeds configured</option>`;
    if (currentTesterVal) testerFeedSelect.value = currentTesterVal;
  }

  renderJournalFilterOptions("active");
  renderJournalFilterOptions("archive");
}

function renderFeedPreviewHtml(previewData) {
  const items = previewData.entries || [];
  if (items.length === 0) {
    return `<p class="muted-label">Feed parsed successfully, but returned 0 entries.</p>`;
  }
  const rows = items
    .slice(0, 10)
    .map((item) => {
      const statusBadge = item.already_seen
        ? `<span class="badge badge-muted">Already in Memory</span>`
        : `<span class="badge">NEW Entry</span>`;
      return `
        <div class="preview-entry-item">
          <div>
            <div>
              ${statusBadge}
              <strong class="preview-entry-title">${escapeHtml(item.title)}</strong>
            </div>
            <div class="muted-label preview-entry-authors">
              ${item.authors ? `${escapeHtml(item.authors)} · ` : ""}
              ${escapeHtml(item.published_at || "")}
            </div>
          </div>
          <button
            type="button"
            class="btn btn-xs btn-secondary btn-use-preview-entry"
            data-title="${escapeHtml(item.title)}"
            data-summary="${escapeHtml(item.summary || "")}"
            data-journal="${escapeHtml(item.journal_title || previewData.feed_title || "")}"
            data-authors="${escapeHtml(item.authors || "")}"
          >
            🔬 Test Query
          </button>
        </div>
      `;
    })
    .join("");

  return `
    <div>
      <div class="split-header-sm">
        <strong>Live Preview: ${escapeHtml(previewData.feed_title)} (${previewData.entry_count} entries parsed)</strong>
      </div>
      ${rows}
    </div>
  `;
}

function renderFeedsList() {
  const container = document.getElementById("feeds-expandable-list");
  if (state.feeds.length === 0) {
    container.innerHTML = `
      <div class="empty-state">
        <h3>No RSS Feeds Configured</h3>
        <p>Click <strong>"+ Add RSS Feed"</strong> to add your favorite scientific journal RSS links.</p>
      </div>
    `;
    return;
  }

  container.innerHTML = state.feeds
    .map((f) => {
      const tagsArr = Array.isArray(f.tags) ? f.tags : [];
      const tagsHtml =
        tagsArr.length > 0
          ? `<span class="feed-tags-wrap">${tagsArr
              .map((t) => `<span class="tag-pill">#${escapeHtml(t)}</span>`)
              .join("")}</span>`
          : "";
      return `
      <details class="expandable-item" data-feed-id="${f.id}">
        <summary>
          <div class="summary-left">
            <span class="expand-chevron" aria-hidden="true">▶</span>
            <input
              type="checkbox"
              class="feed-enable-toggle stop-summary-toggle"
              data-id="${f.id}"
              ${f.enabled ? "checked" : ""}
              title="Enable or disable this feed during updates"
            />
            <strong>${escapeHtml(f.title)}</strong>
            <span class="journal-pill">${escapeHtml(f.category || "General")}</span>
            ${tagsHtml}
            <code>${escapeHtml(f.url)}</code>
          </div>
          <div class="summary-right">
            <span class="muted-label">
              ${Number(f.active_entries || 0)} active · ${Number(f.archived_entries || 0)} archived
            </span>
            <button type="button" class="btn btn-xs btn-secondary btn-test-existing-feed" data-id="${f.id}">
              🔍 Test / Preview
            </button>
          </div>
        </summary>

        <div class="expandable-body">
          <form class="edit-feed-form" data-id="${f.id}">
            <div class="form-grid-4">
              <div class="field">
                <label>Journal / Feed Title</label>
                <input type="text" name="title" class="input" value="${escapeHtml(f.title)}" required />
              </div>
              <div class="field">
                <label>RSS / Atom URL</label>
                <input type="url" name="url" class="input" value="${escapeHtml(f.url)}" autocorrect="off" autocapitalize="none" spellcheck="false" required />
              </div>
              <div class="field">
                <label>Category</label>
                <input type="text" name="category" class="input" value="${escapeHtml(f.category || "General")}" />
              </div>
              <div class="field">
                <label>Tags (comma-separated)</label>
                <input type="text" name="tags" class="input" value="${escapeHtml(formatTagsInput(tagsArr))}" placeholder="e.g. preprint, computational" autocorrect="off" autocapitalize="none" spellcheck="false" />
              </div>
            </div>
            <div class="split-header-sm">
              <div class="muted-label">
                ${f.last_fetched_at ? `Last fetched: ${escapeHtml(f.last_fetched_at)}` : "Never fetched yet"}
                ${f.last_error ? ` · <span style="color:var(--danger)">Error: ${escapeHtml(f.last_error)}</span>` : ""}
              </div>
              <div class="form-actions">
                <button type="button" class="btn btn-sm btn-secondary btn-test-existing-feed" data-id="${f.id}">
                  🔍 Test / Preview
                </button>
                <button type="submit" class="btn btn-sm btn-primary">Save Changes</button>
                <button type="button" class="btn btn-sm btn-danger btn-delete-feed" data-id="${f.id}">Delete Feed</button>
              </div>
            </div>
          </form>
          <div id="feed-preview-box-${f.id}" class="feed-preview-box hidden"></div>
        </div>
      </details>
    `;
    })
    .join("");
}

async function loadFeeds() {
  const data = await apiFetch("/api/feeds");
  state.dirtyTabs.feeds = false;
  state.feeds = (data.feeds || []).slice().sort((a, b) =>
    String(a.title || "").localeCompare(String(b.title || ""), undefined, { sensitivity: "base" })
  );
  populateFeedDropdowns();
  renderFeedsList();
}

// --- Expandable Text & Jev Queries List + Weights + Tester ---

function populateTesterQueriesDropdown() {
  const sel = document.getElementById("tester-query-select");
  if (!sel) return;
  const prevVal = sel.value;
  if (state.queries.length === 0) {
    sel.innerHTML = `<option value="">No queries configured</option>`;
    return;
  }
  sel.innerHTML = state.queries
    .map(
      (q) =>
        `<option value="${q.id}">${escapeGtkLabel(q.name)} [${escapeGtkLabel(formatQueryTypeShort(q.query_type))} · w=${q.weight}]</option>`
    )
    .join("");
  if (prevVal && Array.from(sel.options).some((opt) => opt.value === prevVal)) {
    sel.value = prevVal;
  }
}

function renderScoreLevelsInputs(
  levels = ["Low relevance", "Moderate relevance", "High relevance"],
  { asPlaceholders = false, required = true } = {}
) {
  return levels
    .map((lvl, idx) => {
      const valAttr = asPlaceholders ? "" : `value="${escapeHtml(lvl)}"`;
      const placeholderText = asPlaceholders ? lvl : `Describe level ${idx + 1}...`;
      const reqAttr = required ? "required" : "";
      return `
      <div class="level-row">
        <span class="level-index">Level ${idx + 1}</span>
        <input type="text" class="input score-level-input" ${valAttr} placeholder="${escapeHtml(placeholderText)}" ${reqAttr} />
        <button type="button" class="btn btn-xs btn-ghost btn-remove-level" title="Remove level">✕</button>
      </div>
    `;
    })
    .join("");
}

function renderQueriesList() {
  const container = document.getElementById("queries-expandable-list");
  if (!container) return;
  if (state.queries.length === 0) {
    container.innerHTML = `
      <div class="empty-state">
        <h3>No Queries Configured</h3>
        <p>Click <strong>"+ Add Text Query"</strong> for instant local Author or Title/Abstract rules, or <strong>"+ Add Decision Query"</strong> for AI probability rubrics.</p>
      </div>
    `;
    return;
  }

  container.innerHTML = state.queries
    .map((q) => {
      const isText = isTextQueryType(q.query_type);
      const isAuthorText = q.query_type === "text_author";
      const isScore = q.query_type === "score";
      const trueDesc = !isText && !isScore && q.criteria ? q.criteria.true || "" : "";
      const falseDesc = !isText && !isScore && q.criteria ? q.criteria.false || "" : "";
      const hasSavedScoreLevels = isScore && Array.isArray(q.criteria) && q.criteria.length >= 2;
      const scoreLevels = hasSavedScoreLevels
        ? q.criteria
        : ["e.g. Not relevant", "e.g. Moderately relevant", "e.g. Highly relevant"];

      const editBodyHtml = isText
        ? `
            <form class="edit-query-form" data-id="${q.id}" data-is-text="1">
              <div class="form-grid-3">
                <div class="field">
                  <label>Query Name</label>
                  <input type="text" name="name" class="input" value="${escapeHtml(q.name)}" required />
                </div>
                <div class="field">
                  <label>Target (Either / Or)</label>
                  <select name="query_type" class="select edit-text-target-select">
                    <option value="text_title_abstract" ${!isAuthorText ? "selected" : ""}>Title / Abstract Only</option>
                    <option value="text_author" ${isAuthorText ? "selected" : ""}>Author List Only</option>
                  </select>
                </div>
                <div class="field">
                  <label>Weight (w)</label>
                  <input type="number" name="weight" class="input" value="${q.weight}" step="0.1" required />
                </div>
              </div>

              <div class="field">
                <div class="label-with-help">
                  <label class="edit-text-expr-label">${isAuthorText ? "Author Search Expression" : "Title / Abstract Search Expression"}</label>
                  <button
                    type="button"
                    class="btn-help-circle open-text-query-help"
                    title="Text query syntax and examples"
                    aria-label="Show text query syntax and examples"
                  >?</button>
                </div>
                <input
                  type="text"
                  name="instructions"
                  class="input font-mono-input edit-text-expr-input"
                  value="${escapeHtml(q.instructions)}"
                  autocorrect="off"
                  autocapitalize="none"
                  spellcheck="false"
                  required
                />
                <small class="field-help edit-text-expr-hint">
                  ${
                    isAuthorText
                      ? 'Matches individual authors across formats (<code>J Doe</code>, <code>Jane Doe</code>, <code>Doe</code>, <code>Müller</code> = <code>Muller</code>) with <code>AND</code> / <code>OR</code> / <code>NOT</code>.'
                      : 'Case- &amp; accent-invariant. Supports word wildcards (<code>neur*</code>), exact <code>"phrases"</code>, <code>AND</code>, <code>OR</code>, <code>NOT</code>, and <code>(...)</code>.'
                  }
                </small>
              </div>

              <div class="form-actions">
                <button type="submit" class="btn btn-sm btn-primary">Save &amp; Re-Score Papers</button>
                <button type="button" class="btn btn-sm btn-danger btn-delete-query" data-id="${q.id}">Delete Query</button>
              </div>
            </form>
          `
        : `
            <form class="edit-query-form" data-id="${q.id}" data-is-text="0">
              <div class="form-grid-3">
                <div class="field">
                  <label>Query Name</label>
                  <input type="text" name="name" class="input" value="${escapeHtml(q.name)}" required />
                </div>
                <div class="field">
                  <label>Query Type</label>
                  <select name="query_type" class="select edit-query-type-select">
                    <option value="noul" ${!isScore ? "selected" : ""}>Yes / No Probability (noul)</option>
                    <option value="score" ${isScore ? "selected" : ""}>Ordered Rubric Scale (score)</option>
                  </select>
                </div>
                <div class="field">
                  <label>Weight (w)</label>
                  <input type="number" name="weight" class="input" value="${q.weight}" step="0.1" required />
                </div>
              </div>

              <div class="field">
                <div class="label-with-help">
                  <label>Instructions / Question for Decision Model</label>
                  <button
                    type="button"
                    class="btn-help-circle open-jev-query-help"
                    title="Suggestions and best practices for Decision Model prompts"
                    aria-label="Suggestions and best practices for Decision Model prompts"
                  >?</button>
                </div>
                <textarea name="instructions" class="textarea" rows="2" required>${escapeHtml(q.instructions)}</textarea>
              </div>

              <div class="criteria-subbox edit-noul-box ${isScore ? "hidden" : ""}">
                <p class="criteria-hint">Optional semantic definitions for Yes (True) and No (False):</p>
                <div class="form-grid-2">
                  <div class="field">
                    <label>When True (Yes)</label>
                    <input type="text" name="true_desc" class="input" value="${escapeHtml(trueDesc)}" />
                  </div>
                  <div class="field">
                    <label>When False (No)</label>
                    <input type="text" name="false_desc" class="input" value="${escapeHtml(falseDesc)}" />
                  </div>
                </div>
              </div>

              <div class="criteria-subbox edit-score-box ${!isScore ? "hidden" : ""}">
                <div class="split-header-sm">
                  <p class="criteria-hint">Ordered Rubric Levels (Lowest <code>[0]</code> to Highest <code>[K-1]</code>):</p>
                  <button type="button" class="btn btn-xs btn-secondary btn-add-edit-level">+ Add Level</button>
                </div>
                <div class="levels-list edit-levels-container">
                  ${renderScoreLevelsInputs(scoreLevels, { asPlaceholders: !hasSavedScoreLevels, required: isScore })}
                </div>
              </div>

              <div class="form-actions">
                <button type="submit" class="btn btn-sm btn-primary">Save Query</button>
                <button type="button" class="btn btn-sm btn-danger btn-delete-query" data-id="${q.id}">Delete Query</button>
              </div>
            </form>
          `;

      return `
        <details class="expandable-item" data-query-id="${q.id}">
          <summary>
            <div class="summary-left">
              <span class="expand-chevron" aria-hidden="true">▶</span>
              <input
                type="checkbox"
                class="query-enable-toggle stop-summary-toggle"
                data-id="${q.id}"
                ${q.enabled ? "checked" : ""}
                title="Include this query in weighted sum ranking"
              />
              <strong>${escapeHtml(q.name)}</strong>
              <span class="type-badge ${escapeHtml(q.query_type)}">
                ${escapeHtml(formatQueryTypeBadge(q.query_type))}
              </span>
            </div>

            <div class="summary-right">
              <label class="weight-inline-box stop-summary-toggle ${Number(q.weight) < 0 ? "penalty" : ""}" title="Weight in weighted sum (negative weights subtract from paper ranking)">
                <span>${Number(q.weight) < 0 ? "Penalty w:" : "Weight:"}</span>
                <input
                  type="number"
                  class="weight-inline-input query-quick-weight stop-summary-toggle"
                  data-id="${q.id}"
                  value="${q.weight}"
                  step="0.1"
                />
              </label>
              <button type="button" class="btn btn-xs btn-secondary btn-select-query-in-tester" data-id="${q.id}">
                🔬 Test
              </button>
            </div>
          </summary>

          <div class="expandable-body">
            ${editBodyHtml}
          </div>
        </details>
      `;
    })
    .join("");
}

async function loadQueries() {
  const data = await apiFetch("/api/queries");
  state.dirtyTabs.queries = false;
  state.queries = data.queries || [];
  populateTesterQueriesDropdown();
  renderQueriesList();
  renderRankingTabsAndPanel();
}

// --- Interactive Single-Query Tester (Text & Jev) ---

async function loadEntriesForTesterFeed() {
  const feedId = document.getElementById("tester-feed-select").value;
  if (!feedId) {
    showToast("Please select an RSS feed first.", "error");
    return;
  }
  const btn = document.getElementById("btn-tester-load-feed");
  const entrySelect = document.getElementById("tester-entry-select");
  btn.disabled = true;
  btn.textContent = "Fetching...";

  try {
    const data = await apiFetch("/api/feeds/test", {
      method: "POST",
      body: JSON.stringify({ feed_id: Number(feedId), max_entries: 25 }),
    });
    state.testerEntries = data.entries || [];
    if (state.testerEntries.length === 0) {
      entrySelect.innerHTML = `<option value="">No entries returned by feed</option>`;
      return;
    }
    entrySelect.innerHTML = state.testerEntries
      .map((e, idx) => `<option value="${idx}">${escapeGtkLabel(e.title)}</option>`)
      .join("");
    selectTesterEntryByIndex(0);
    showToast(`Loaded ${state.testerEntries.length} entries from ${data.feed_title}`, "success");
  } catch (err) {
    showToast(err.message, "error");
  } finally {
    btn.disabled = false;
    btn.textContent = "Fetch Entries";
  }
}

function selectTesterEntryByIndex(idx) {
  const entry = state.testerEntries[Number(idx)];
  if (!entry) return;
  document.getElementById("tester-entry-title").value = entry.title || "";
  const authorsInp = document.getElementById("tester-entry-authors");
  if (authorsInp) authorsInp.value = entry.authors || "";
  document.getElementById("tester-entry-summary").value = entry.summary || "";
}

function renderTesterResult(res) {
  const box = document.getElementById("tester-result-box");
  box.classList.remove("hidden");

  const normPct = (Number(res.normalized_score) * 100).toFixed(1);
  const raw = res.raw_response || {};
  const isText = isTextQueryType(res.query_type);
  let barsHtml = "";

  if (isText) {
    const isMatch = Number(res.normalized_score || 0) >= 0.5;
    const matchedList =
      res.query_type === "text_author"
        ? Array.isArray(raw.matched_authors)
          ? raw.matched_authors
          : []
        : Array.isArray(raw.matched_terms)
          ? raw.matched_terms
          : [];
    barsHtml = `
      <div class="prob-bar-row">
        <div class="prob-bar-label">
          <span>${res.query_type === "text_author" ? "Author Match" : "Title / Abstract Match"}</span>
          <strong>${isMatch ? "MATCH (100%)" : "NO MATCH (0%)"}</strong>
        </div>
        <div class="prob-bar-track">
          <div class="prob-bar-fill" style="width:${isMatch ? 100 : 0}%"></div>
        </div>
      </div>
      ${
        matchedList.length > 0
          ? `<div class="muted-label" style="margin-top:0.4rem;">Matched: <code>${escapeHtml(matchedList.join(", "))}</code></div>`
          : ""
      }
    `;
  } else if (res.query_type === "noul") {
    const yesProb = Number(raw.noul ?? res.normalized_score ?? 0) * 100;
    const noProb = Math.max(0, 100 - yesProb);
    barsHtml = `
      <div class="prob-bar-row">
        <div class="prob-bar-label"><span>Yes (True)</span><strong>${yesProb.toFixed(1)}%</strong></div>
        <div class="prob-bar-track"><div class="prob-bar-fill" style="width:${yesProb}%"></div></div>
      </div>
      <div class="prob-bar-row">
        <div class="prob-bar-label"><span>No (False)</span><strong>${noProb.toFixed(1)}%</strong></div>
        <div class="prob-bar-track"><div class="prob-bar-fill" style="width:${noProb}%;background:var(--text-faint)"></div></div>
      </div>
    `;
  } else if (res.query_type === "score" && Array.isArray(raw.legend)) {
    const probs = Array.isArray(raw.probabilities) ? raw.probabilities : [];
    barsHtml = raw.legend
      .map((label, i) => {
        const p = Number(probs[i] || 0) * 100;
        return `
          <div class="prob-bar-row">
            <div class="prob-bar-label">
              <span>Level ${i + 1}: ${escapeHtml(label)}</span>
              <strong>${p.toFixed(1)}%</strong>
            </div>
            <div class="prob-bar-track"><div class="prob-bar-fill" style="width:${p}%"></div></div>
          </div>
        `;
      })
      .join("");
  }

  box.innerHTML = `
    <div class="split-header-sm">
      <strong>${isText ? "Text Query Result" : "Decision Result"}: ${escapeHtml(res.query_name)}</strong>
      <span class="badge">${escapeHtml(res.display_value || "")}</span>
    </div>
    <div class="muted-label" style="margin-bottom:0.5rem">
      ${
        isText
          ? `Engine: <code>Local Deterministic Matcher (0 API calls)</code>`
          : `Model: <code>${escapeHtml(res.model || state.settings.jev_model || "")}</code>${
              res.api_url ? ` · Endpoint: <code>${escapeHtml(res.api_url)}</code>` : ""
            }`
      }
    </div>
    <div class="muted-label" style="margin-bottom:0.5rem">
      Normalized Score: <strong>${Number(res.normalized_score).toFixed(4)} (${normPct}%)</strong> ·
      Weight: <code>${res.weight}</code> ·
      Weighted Contribution: <strong>${Number(res.weighted_contribution).toFixed(4)}</strong>
      ${!isText && raw.confidence !== undefined && raw.confidence !== null ? ` · Confidence: <strong>${(Number(raw.confidence) * 100).toFixed(1)}%</strong>` : ""}
    </div>
    ${barsHtml}
    <details style="margin-top:0.75rem">
      <summary style="font-size:0.78rem;cursor:pointer;color:var(--text-muted)">Inspect Raw Evaluation Details</summary>
      <pre role="region" aria-label="Raw Query Evaluation Details" tabindex="0" style="font-size:0.74rem;overflow-x:auto;background:var(--surface);padding:0.6rem;border-radius:4px;border:1px solid var(--border)"><code>${escapeHtml(
        JSON.stringify({ response: res.raw_response, request: res.request_preview }, null, 2)
      )}</code></pre>
    </details>
  `;
}

async function runSingleJevTest() {
  const title = document.getElementById("tester-entry-title").value.trim();
  const authors = (document.getElementById("tester-entry-authors")?.value || "").trim();
  const summary = document.getElementById("tester-entry-summary").value.trim();
  const queryId = document.getElementById("tester-query-select").value;

  if (!queryId) {
    showToast("Please select a query to test.", "error");
    return;
  }

  const selectedQuery = state.queries.find((q) => Number(q.id) === Number(queryId));
  const isText = selectedQuery && isTextQueryType(selectedQuery.query_type);

  if (selectedQuery && selectedQuery.query_type === "text_author") {
    if (!authors && !title && !summary) {
      showToast("Please pick an RSS entry or enter author names to test.", "error");
      return;
    }
  } else if (!title && !summary) {
    showToast("Please pick an RSS entry (or enter a title/abstract) to test.", "error");
    return;
  }

  const btn = document.getElementById("btn-run-jev-test");
  btn.disabled = true;
  btn.textContent = isText ? "⏳ Evaluating Local Text Query..." : "⏳ Querying Decision Model...";

  try {
    const selectedIdx = document.getElementById("tester-entry-select").value;
    const entryMeta = state.testerEntries[Number(selectedIdx)] || {};
    const res = await apiFetch("/api/queries/test", {
      method: "POST",
      body: JSON.stringify({
        query_id: Number(queryId),
        entry: {
          journal_title: entryMeta.journal_title || "",
          title,
          authors,
          published_at: entryMeta.published_at || "",
          summary,
          link: entryMeta.link || "",
        },
      }),
    });
    renderTesterResult(res);
    showToast(isText ? "Text query evaluated locally!" : "Decision query evaluated!", "success");
  } catch (err) {
    showToast(err.message, "error");
    if (!isText && err.message.toLowerCase().includes("locked")) {
      openAuthModal(false);
    }
  } finally {
    btn.disabled = false;
    btn.textContent = "▶ Run Individual Query";
  }
}

// --- Settings & Multi-Provider Decision Configuration ---

function populateProviderSelects() {
  const providers = state.providers || [];
  if (providers.length === 0) return;

  const groups = new Map();
  for (const p of providers) {
    const cat = p.group || "Decision Providers";
    if (!groups.has(cat)) groups.set(cat, []);
    groups.get(cat).push(p);
  }

  let html = "";
  for (const [cat, items] of groups.entries()) {
    html += `<optgroup label="${escapeGtkLabel(cat)}">`;
    for (const p of items) {
      html += `<option value="${escapeHtml(p.id)}">${escapeGtkLabel(p.name)}</option>`;
    }
    html += `</optgroup>`;
  }

  const settingSelect = document.getElementById("setting-ai-provider");
  const setupSelect = document.getElementById("setup-provider-select");
  if (settingSelect) settingSelect.innerHTML = html;
  if (setupSelect) setupSelect.innerHTML = html;
}

function populateModelDatalist(models = []) {
  const datalist = document.getElementById("provider-model-datalist");
  if (!datalist) return;
  datalist.innerHTML = models
    .map((m) => `<option value="${escapeHtml(m)}"></option>`)
    .join("");
}

function updateSettingsProviderPreview(providerId, applyPresetDefaults = false) {
  const spec = findProviderSpec(providerId);
  const descEl = document.getElementById("setting-provider-desc");
  const portalUrlEl = document.getElementById("setting-portal-url-display");
  const customMetaBox = document.getElementById("setting-custom-meta-box");
  const apiUrlInp = document.getElementById("setting-provider-api-url");
  const modelInp = document.getElementById("setting-jev-model");

  if (applyPresetDefaults) {
    if (apiUrlInp && spec.id !== "custom") {
      apiUrlInp.value = spec.api_url;
    }
    if (modelInp) {
      modelInp.value = spec.default_model;
    }
    setSelectedRadioValue("provider_wire_format", spec.wire_format || "systemone");
  }

  const customName = (document.getElementById("setting-custom-provider-name")?.value || "").trim();
  const customPortal = (document.getElementById("setting-custom-portal-url")?.value || "").trim();
  const activeUrl = (apiUrlInp?.value || spec.api_url || "").trim();

  if (descEl) {
    descEl.textContent = `${spec.description} Active URL: ${activeUrl}`;
  }
  if (portalUrlEl) {
    const link = customPortal || spec.portal_url || "(local / optional — set below)";
    const label = spec.id === "custom" && customName ? `${customName}: ${link}` : link;
    portalUrlEl.textContent = label;
  }
  if (customMetaBox) {
    const isCustomLike = spec.id === "custom" || spec.id === "litellm" || spec.id === "local-decider";
    customMetaBox.classList.toggle("hidden", !isCustomLike);
  }

  populateModelDatalist(spec.recommended_models || ["typesafe/jev-1.14"]);
}

async function loadSettings() {
  const data = await apiFetch("/api/settings");
  state.settings = { ...state.settings, ...(data.settings || {}) };
  if (Array.isArray(data.providers) && data.providers.length > 0) {
    state.providers = data.providers;
    populateProviderSelects();
  }
  if (data.active_provider) {
    state.activeProvider = data.active_provider;
  }
  updateCountsUI(data.counts);
  if (data.app_version) {
    updateAppVersionAndBackupsUI(data.app_version, data.upgrade_report);
  }
  if (data.pruned_archived && data.pruned_archived > 0) {
    showToast(
      `Cleaned up ${data.pruned_archived} archived entry(s) older than 1 month.`,
      "info"
    );
  }
  const provId =
    (data.active_provider && data.active_provider.provider_id) ||
    state.settings.ai_provider ||
    "openrouter";
  const spec = findProviderSpec(provId);
  const settingSelect = document.getElementById("setting-ai-provider");
  if (settingSelect) settingSelect.value = spec.id;

  const wireFormat =
    (data.active_provider && data.active_provider.wire_format) ||
    state.settings.provider_wire_format ||
    spec.wire_format ||
    "systemone";
  setSelectedRadioValue("provider_wire_format", wireFormat);

  const apiUrlEl = document.getElementById("setting-provider-api-url");
  const modelEl = document.getElementById("setting-jev-model");
  const customNameEl = document.getElementById("setting-custom-provider-name");
  const customPortalEl = document.getElementById("setting-custom-portal-url");

  if (apiUrlEl) {
    apiUrlEl.value =
      (data.active_provider && data.active_provider.api_url) ||
      state.settings.provider_api_url ||
      spec.api_url;
  }
  if (modelEl) {
    modelEl.value =
      (data.active_provider && data.active_provider.model) ||
      state.settings.jev_model ||
      spec.default_model;
  }
  if (customNameEl) customNameEl.value = state.settings.custom_provider_name || "";
  if (customPortalEl) customPortalEl.value = state.settings.custom_portal_url || "";

  document.getElementById("setting-max-entries").value =
    state.settings.max_entries_per_feed || "25";

  updateSettingsProviderPreview(spec.id, false);
}

// --- TOML Export & Import with Interactive Conflict Resolution ---

async function openExportTomlDialog() {
  const dialog = document.getElementById("export-toml-dialog");
  if (!dialog) return;
  try {
    const data = await apiFetch("/api/config/export");
    state.exportTomlText = data.toml || "";
    state.exportSuggestedFilename = data.suggested_filename || "rss_ranking_config.toml";

    const summaryEl = document.getElementById("export-toml-summary");
    if (summaryEl) {
      const rkCount = Number(data.rankings_count || 0);
      const rkNote = rkCount > 0 ? `, and ${rkCount} custom ranking tab(s)` : "";
      summaryEl.textContent = `Prepared ${data.feeds_count} RSS feed(s), ${data.rules_count} query rule(s)${rkNote}. API keys are never included.`;
    }
    const pathInp = document.getElementById("export-toml-path-input");
    if (pathInp) {
      pathInp.value = data.default_export_path || `${state.workspace.data_dir}/rss_ranking_config.toml`;
    }
    const codeEl = document.getElementById("export-toml-preview-code");
    if (codeEl) {
      codeEl.textContent = state.exportTomlText;
    }

    if (!dialog.open) {
      dialog.showModal();
    }
  } catch (err) {
    showToast(err.message || "Failed to generate TOML export.", "error");
  }
}

async function downloadExportTomlViaBrowser() {
  const text = state.exportTomlText || "";
  const filename = state.exportSuggestedFilename || "rss_ranking_config.toml";
  if (!text) return;

  if (typeof window.showSaveFilePicker === "function") {
    try {
      const handle = await window.showSaveFilePicker({
        suggestedName: filename,
        types: [
          {
            description: "TOML Configuration File",
            accept: { "application/toml": [".toml"], "text/plain": [".toml"] },
          },
        ],
      });
      const writable = await handle.createWritable();
      await writable.write(text);
      await writable.close();
      showToast(`Saved ${filename}!`, "success");
      return;
    } catch (err) {
      if (err && err.name === "AbortError") return;
    }
  }

  const blob = new Blob([text], { type: "application/toml;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
  showToast(`Triggered download of ${filename}. (If your desktop webview blocks downloads, use "Save to File" above.)`, "info");
}

function renderFeedComparisonHtml(feedObj, isIncoming) {
  const title = isIncoming ? feedObj.name : feedObj.title;
  const tags = Array.isArray(feedObj.tags) ? feedObj.tags : [];
  const tagsText = tags.length > 0 ? tags.map((t) => `#${t}`).join(", ") : "(none)";
  const enabledText = feedObj.enabled ? "Enabled" : "Disabled";
  return `
    <div><strong>Name:</strong> ${escapeHtml(title || "")}</div>
    <div><strong>URL:</strong> <code>${escapeHtml(feedObj.url || "")}</code></div>
    <div><strong>Category:</strong> ${escapeHtml(feedObj.category || "General")}</div>
    <div><strong>Tags:</strong> ${escapeHtml(tagsText)}</div>
    <div><strong>Status:</strong> ${escapeHtml(enabledText)}</div>
  `;
}

function renderRuleComparisonHtml(ruleObj) {
  const qtype = ruleObj.query_type || "noul";
  const weight = Number(ruleObj.weight ?? 1.0);
  const enabledText = ruleObj.enabled ? "Enabled" : "Disabled";
  let critHtml = "";
  if (qtype === "score") {
    const lvls = Array.isArray(ruleObj.levels)
      ? ruleObj.levels
      : Array.isArray(ruleObj.criteria)
        ? ruleObj.criteria
        : [];
    critHtml = `<div><strong>Levels (${lvls.length}):</strong> ${escapeHtml(lvls.join(" → "))}</div>`;
  } else if (!isTextQueryType(qtype)) {
    const t = ruleObj.true_description || (ruleObj.criteria && ruleObj.criteria.true) || "";
    const f = ruleObj.false_description || (ruleObj.criteria && ruleObj.criteria.false) || "";
    if (t) critHtml += `<div><strong>True:</strong> ${escapeHtml(t)}</div>`;
    if (f) critHtml += `<div><strong>False:</strong> ${escapeHtml(f)}</div>`;
  }
  return `
    <div><strong>Type:</strong> ${escapeHtml(formatQueryTypeBadge(qtype))}</div>
    <div><strong>Weight:</strong> <code>${weight > 0 ? "+" : ""}${weight}</code> · <strong>${escapeHtml(enabledText)}</strong></div>
    <div><strong>${isTextQueryType(qtype) ? "Expression:" : "Instructions:"}</strong> <code>${escapeHtml(ruleObj.instructions || "")}</code></div>
    ${critHtml}
  `;
}

function renderRankingComparisonHtml(rkObj) {
  const isAll = Boolean(rkObj.all_rules || rkObj.use_all_queries);
  const isDef = Boolean(rkObj.default || rkObj.is_default);
  let rules = Array.isArray(rkObj.rules) ? rkObj.rules : null;
  if (!rules && Array.isArray(rkObj.query_ids)) {
    const qMap = new Map(state.queries.map((q) => [Number(q.id), q.name]));
    rules = rkObj.query_ids.map((id) => qMap.get(Number(id))).filter(Boolean);
  }
  const safeRules = rules || [];
  const rulesText = isAll
    ? "All queries (auto-includes new queries)"
    : safeRules.length > 0
      ? escapeHtml(safeRules.join(", "))
      : "(empty subset)";
  return `
    <div><strong>Name:</strong> ${escapeHtml(rkObj.name || "")}${isDef ? " <em>(Primary Ranking)</em>" : ""}</div>
    <div><strong>Included Queries${isAll ? "" : ` (${safeRules.length})`}:</strong> ${rulesText}</div>
  `;
}

function renderCurrentImportConflict() {
  const flow = state.importFlow;
  if (!flow || flow.index >= flow.conflicts.length) return;

  const item = flow.conflicts[flow.index];
  const total = flow.conflicts.length;
  const newRkCount = Array.isArray(flow.preview.new_rankings) ? flow.preview.new_rankings.length : 0;
  const rkOverview = newRkCount > 0 ? `, ${newRkCount} new ranking tab(s)` : "";

  document.getElementById("conflict-progress-badge").textContent = `Conflict ${flow.index + 1} of ${total}`;
  document.getElementById("conflict-overview-text").textContent =
    `TOML contains ${flow.preview.new_feeds.length} new feed(s), ${flow.preview.new_rules.length} new query rule(s)${rkOverview}, and ${total} existing item(s) that already exist in RSS-DecisionRanking4Science.`;

  const typeBadge = document.getElementById("conflict-item-type-badge");
  const nameEl = document.getElementById("conflict-item-name");
  const existingEl = document.getElementById("conflict-existing-details");
  const incomingEl = document.getElementById("conflict-incoming-details");

  if (item.kind === "feed") {
    typeBadge.className = "type-badge noul";
    typeBadge.textContent = "RSS Feed";
    nameEl.textContent = `${item.incoming.name} (${item.incoming.url})`;
    existingEl.innerHTML = renderFeedComparisonHtml(item.existing, false);
    incomingEl.innerHTML = renderFeedComparisonHtml(item.incoming, true);
  } else if (item.kind === "ranking") {
    typeBadge.className = "type-badge text_title_abstract";
    typeBadge.textContent = "Ranking Tab";
    nameEl.textContent = item.incoming.name;
    existingEl.innerHTML = renderRankingComparisonHtml(item.existing);
    incomingEl.innerHTML = renderRankingComparisonHtml(item.incoming);
  } else {
    typeBadge.className = "type-badge score";
    typeBadge.textContent = "Query Rule";
    nameEl.textContent = item.incoming.name;
    existingEl.innerHTML = renderRuleComparisonHtml(item.existing);
    incomingEl.innerHTML = renderRuleComparisonHtml(item.incoming);
  }

  const noBtn = document.getElementById("btn-conflict-no");
  if (noBtn) noBtn.focus();
}

async function finishTomlImportFlow(overrideAll = false) {
  const flow = state.importFlow;
  if (!flow) return;
  const dialog = document.getElementById("import-conflict-dialog");
  state.importFlow = null;
  if (dialog && dialog.open) {
    dialog.close("applied");
  }

  try {
    const res = await apiFetch("/api/config/import/apply", {
      method: "POST",
      body: JSON.stringify({
        toml: flow.tomlText,
        override_all: overrideAll,
        override_feed_urls: Array.from(flow.overrideFeedUrls),
        override_rule_names: Array.from(flow.overrideRuleNames),
        override_ranking_names: Array.from(flow.overrideRankingNames || []),
      }),
    });
    updateCountsUI(res.counts);
    await Promise.all([loadFeeds(), loadQueries(), loadRankings(), loadSettings()]);
    await loadActiveEntries();
    const rkPart =
      Number(res.rankings_added || 0) + Number(res.rankings_overridden || 0) > 0
        ? ` · +${res.rankings_added || 0} rankings (${res.rankings_overridden || 0} overridden)`
        : "";
    showToast(
      `TOML imported: +${res.feeds_added} feeds (${res.feeds_overridden} overridden, ${res.feeds_skipped} kept) · +${res.rules_added} rules (${res.rules_overridden} overridden, ${res.rules_skipped} kept)${rkPart}.`,
      "success"
    );
  } catch (err) {
    showToast(err.message || "Failed to apply TOML import.", "error");
  }
}

function cancelTomlImportFlow(silent = false) {
  const dialog = document.getElementById("import-conflict-dialog");
  const wasActive = Boolean(state.importFlow);
  state.importFlow = null;
  if (dialog && dialog.open) {
    dialog.close("cancelled");
  }
  if (wasActive && !silent) {
    showToast("TOML import cancelled — no changes were made.", "info");
  }
}

async function startTomlImportFlow(tomlText) {
  try {
    const preview = await apiFetch("/api/config/import/preview", {
      method: "POST",
      body: JSON.stringify({ toml: tomlText }),
    });

    const conflicts = [
      ...(preview.conflicting_feeds || []).map((c) => ({ kind: "feed", ...c })),
      ...(preview.conflicting_rules || []).map((c) => ({ kind: "rule", ...c })),
      ...(preview.conflicting_rankings || []).map((c) => ({ kind: "ranking", ...c })),
    ];

    state.importFlow = {
      tomlText,
      preview,
      conflicts,
      index: 0,
      overrideFeedUrls: new Set(),
      overrideRuleNames: new Set(),
      overrideRankingNames: new Set(),
    };

    if (conflicts.length === 0) {
      await finishTomlImportFlow(false);
      return;
    }

    renderCurrentImportConflict();
    const dialog = document.getElementById("import-conflict-dialog");
    if (dialog && !dialog.open) {
      dialog.showModal();
    }
  } catch (err) {
    state.importFlow = null;
    showToast(err.message || "Invalid TOML file.", "error");
  }
}

// --- Appearance & Fonts Settings ---

const APPEARANCE_STORAGE_KEYS = {
  theme: "rss_dr4s_theme",
  colorTheme: "rss_dr4s_color_theme",
  paperFont: "rss_dr4s_paper_font",
  paperFontSize: "rss_dr4s_paper_font_size",
};

const APPEARANCE_VALID_VALUES = {
  theme: new Set(["dark", "light"]),
  colorTheme: new Set(["blue", "green", "dandelion", "salmon"]),
  paperFont: new Set(["sans", "serif"]),
  paperFontSize: new Set(["sm", "md", "lg", "xl"]),
};

const APPEARANCE_DEFAULTS = {
  theme: "dark",
  colorTheme: "blue",
  paperFont: "sans",
  paperFontSize: "md",
};

function sanitizeAppearanceValue(key, raw) {
  return APPEARANCE_VALID_VALUES[key]?.has(raw) ? raw : APPEARANCE_DEFAULTS[key];
}

function initAppearanceSettings() {
  const root = document.documentElement;
  const metaColorScheme = document.querySelector('meta[name="color-scheme"]');

  function syncRadioGroup(name, value) {
    document.querySelectorAll(`input[name="${name}"]`).forEach((input) => {
      input.checked = input.value === value;
    });
  }

  function applyAppearance(partial = {}) {
    const theme = sanitizeAppearanceValue(
      "theme",
      partial.theme ?? root.getAttribute("data-theme")
    );
    const colorTheme = sanitizeAppearanceValue(
      "colorTheme",
      partial.colorTheme ?? root.getAttribute("data-color-theme")
    );
    const paperFont = sanitizeAppearanceValue(
      "paperFont",
      partial.paperFont ?? root.getAttribute("data-paper-font")
    );
    const paperFontSize = sanitizeAppearanceValue(
      "paperFontSize",
      partial.paperFontSize ?? root.getAttribute("data-paper-font-size")
    );

    root.setAttribute("data-theme", theme);
    root.setAttribute("data-color-theme", colorTheme);
    root.setAttribute("data-paper-font", paperFont);
    root.setAttribute("data-paper-font-size", paperFontSize);
    if (metaColorScheme) {
      metaColorScheme.content = theme === "light" ? "light" : "dark";
    }

    syncRadioGroup("appearance_mode", theme);
    syncRadioGroup("appearance_color_theme", colorTheme);
    syncRadioGroup("appearance_paper_font", paperFont);
    syncRadioGroup("appearance_paper_font_size", paperFontSize);
  }

  function persistAppearance(storageKey, value) {
    try {
      localStorage.setItem(storageKey, value);
    } catch (_e) {
      // Ignore storage errors (e.g. restricted storage)
    }
  }

  function bindRadioGroup(inputName, prefKey) {
    document.querySelectorAll(`input[name="${inputName}"]`).forEach((input) => {
      input.addEventListener("change", () => {
        if (!input.checked) return;
        const nextVal = sanitizeAppearanceValue(prefKey, input.value);
        persistAppearance(APPEARANCE_STORAGE_KEYS[prefKey], nextVal);
        applyAppearance({ [prefKey]: nextVal });
      });
    });
  }

  applyAppearance({
    theme: root.getAttribute("data-theme"),
    colorTheme: root.getAttribute("data-color-theme"),
    paperFont: root.getAttribute("data-paper-font"),
    paperFontSize: root.getAttribute("data-paper-font-size"),
  });

  bindRadioGroup("appearance_mode", "theme");
  bindRadioGroup("appearance_color_theme", "colorTheme");
  bindRadioGroup("appearance_paper_font", "paperFont");
  bindRadioGroup("appearance_paper_font_size", "paperFontSize");

  window.addEventListener("storage", (e) => {
    if (e.key === APPEARANCE_STORAGE_KEYS.theme && e.newValue) {
      applyAppearance({ theme: e.newValue });
    } else if (e.key === APPEARANCE_STORAGE_KEYS.colorTheme && e.newValue) {
      applyAppearance({ colorTheme: e.newValue });
    } else if (e.key === APPEARANCE_STORAGE_KEYS.paperFont && e.newValue) {
      applyAppearance({ paperFont: e.newValue });
    } else if (e.key === APPEARANCE_STORAGE_KEYS.paperFontSize && e.newValue) {
      applyAppearance({ paperFontSize: e.newValue });
    }
  });
}

// --- Live SQLite Watcher & Feed Progress Event Listener (Tauri) ---

function setStepRowState(rowEl, statEl, stepState, statText) {
  if (rowEl) {
    rowEl.dataset.state = stepState;
    const ind = rowEl.querySelector(".step-indicator");
    if (ind) {
      ind.textContent = stepState === "done" ? "✓" : stepState === "active" ? "●" : "○";
    }
  }
  if (statEl && statText !== undefined) {
    statEl.textContent = statText;
  }
}

function openFeedUpdateModal(evaluateUnscoredActive = false) {
  const dialog = document.getElementById("feed-update-dialog");
  if (!dialog) return;

  const titleEl = document.getElementById("feed-update-modal-title");
  const pctBadge = document.getElementById("feed-update-pct-badge");
  const discoverySummary = document.getElementById("feed-update-discovery-summary");
  const phaseLabel = document.getElementById("feed-update-phase-label");
  const progressEl = document.getElementById("feed-update-progress");
  const currentItemEl = document.getElementById("feed-update-current-item");
  const cancelBtn = document.getElementById("btn-cancel-feed-update");

  if (titleEl) {
    titleEl.textContent = evaluateUnscoredActive
      ? "Updating & Scoring Papers…"
      : "Updating RSS Feeds…";
  }
  if (pctBadge) pctBadge.textContent = "Checking…";
  if (discoverySummary) {
    discoverySummary.textContent = "Checking enabled journal feeds for new papers…";
  }
  if (phaseLabel) phaseLabel.textContent = "Fetching RSS feeds…";
  if (progressEl) {
    progressEl.max = 100;
    progressEl.removeAttribute("value");
  }
  if (currentItemEl) currentItemEl.textContent = "";
  if (cancelBtn) {
    cancelBtn.disabled = false;
    cancelBtn.textContent = "Cancel";
  }

  setStepRowState(
    document.getElementById("step-row-feeds"),
    document.getElementById("step-stat-feeds"),
    "active",
    "Starting…"
  );
  setStepRowState(
    document.getElementById("step-row-abstracts"),
    document.getElementById("step-stat-abstracts"),
    "pending",
    "Waiting"
  );
  setStepRowState(
    document.getElementById("step-row-jev"),
    document.getElementById("step-stat-jev"),
    "pending",
    "Waiting"
  );

  if (!dialog.open) {
    dialog.showModal();
  }
}

function applyFeedUpdateProgress(p) {
  if (!p) return;
  const pctBadge = document.getElementById("feed-update-pct-badge");
  const discoverySummary = document.getElementById("feed-update-discovery-summary");
  const phaseLabel = document.getElementById("feed-update-phase-label");
  const progressEl = document.getElementById("feed-update-progress");
  const currentItemEl = document.getElementById("feed-update-current-item");

  const stepFeeds = document.getElementById("step-row-feeds");
  const statFeeds = document.getElementById("step-stat-feeds");
  const stepAbs = document.getElementById("step-row-abstracts");
  const statAbs = document.getElementById("step-stat-abstracts");
  const stepJev = document.getElementById("step-row-jev");
  const statJev = document.getElementById("step-stat-jev");

  const phase = p.phase || "fetching_feeds";
  const feedsTotal = Number(p.feeds_total || 0);
  const feedsDone = Number(p.feeds_completed || 0);
  const newFound = Number(p.new_entries_found || 0);
  const skippedKnown = Number(p.skipped_known || 0);
  const absTotal = Number(p.abstracts_total || 0);
  const absDone = Number(p.abstracts_completed || 0);
  const absEnriched = Number(p.abstracts_enriched || 0);
  const jevTotal = Number(p.jev_total || 0);
  const jevDone = Number(p.jev_completed || 0);
  const totalUnits = Number(p.overall_total_units || 0);
  const doneUnits = Number(p.overall_completed_units || 0);

  if (phase === "fetching_feeds") {
    if (progressEl) progressEl.removeAttribute("value");
    if (pctBadge) {
      pctBadge.textContent = feedsTotal > 0 ? `${feedsDone}/${feedsTotal} feeds` : "Checking…";
    }
    if (discoverySummary) {
      discoverySummary.textContent =
        feedsTotal > 0
          ? `Checking ${feedsTotal} enabled RSS feed${feedsTotal === 1 ? "" : "s"} (${feedsDone} done)…`
          : "Scanning active entries…";
    }
    setStepRowState(
      stepFeeds,
      statFeeds,
      "active",
      feedsTotal > 0 ? `${feedsDone} / ${feedsTotal}` : "Checking…"
    );
    setStepRowState(stepAbs, statAbs, "pending", "Waiting");
    setStepRowState(stepJev, statJev, "pending", "Waiting");
  } else {
    if (discoverySummary) {
      const extraUnscored = Math.max(0, jevTotal - newFound);
      const unscoredNote = extraUnscored > 0 ? ` · +${extraUnscored} unscored active` : "";
      discoverySummary.textContent = `Discovered ${newFound} new paper${
        newFound === 1 ? "" : "s"
      } (${skippedKnown} already remembered${unscoredNote})`;
    }

    if (progressEl) {
      if (totalUnits > 0) {
        const clamped = Math.min(doneUnits, totalUnits);
        progressEl.max = totalUnits;
        progressEl.value = clamped;
        if (pctBadge) {
          pctBadge.textContent = `${Math.round((clamped / totalUnits) * 100)}%`;
        }
      } else {
        progressEl.max = 1;
        progressEl.value = 1;
        if (pctBadge) pctBadge.textContent = "100%";
      }
    }

    setStepRowState(
      stepFeeds,
      statFeeds,
      "done",
      `${feedsDone} / ${feedsTotal} (${newFound} new)`
    );

    if (phase === "enriching_abstracts") {
      setStepRowState(
        stepAbs,
        statAbs,
        "active",
        `${absDone} / ${absTotal} (${absEnriched} enriched)`
      );
      setStepRowState(
        stepJev,
        statJev,
        "pending",
        jevTotal > 0 ? `0 / ${jevTotal}` : "Waiting"
      );
    } else if (phase === "saving_entries" || phase === "scoring_jev") {
      setStepRowState(
        stepAbs,
        statAbs,
        "done",
        absTotal === 0
          ? "Complete in RSS"
          : `${absDone} / ${absTotal} (${absEnriched} enriched)`
      );
      setStepRowState(
        stepJev,
        statJev,
        jevTotal > 0 ? "active" : "done",
        jevTotal > 0 ? `${jevDone} / ${jevTotal}` : "0 queued"
      );
    } else if (phase === "done") {
      setStepRowState(
        stepAbs,
        statAbs,
        "done",
        absTotal === 0
          ? "Complete in RSS"
          : `${absDone} / ${absTotal} (${absEnriched} enriched)`
      );
      setStepRowState(
        stepJev,
        statJev,
        "done",
        jevTotal > 0 ? `${jevDone} / ${jevTotal} ranked` : "0 queued"
      );
    }
  }

  if (phaseLabel && p.message) {
    phaseLabel.textContent = p.message;
  }
  if (currentItemEl) {
    currentItemEl.textContent = p.current_item_title ? p.current_item_title : "";
  }
}

function closeFeedUpdateModal() {
  const dialog = document.getElementById("feed-update-dialog");
  if (dialog && dialog.open) {
    dialog.close();
  }
}

function initTauriLiveSync() {
  const listenFn =
    (window.__TAURI__ && window.__TAURI__.event && window.__TAURI__.event.listen) ||
    (window.__TAURI_INTERNALS__ &&
      window.__TAURI__ &&
      window.__TAURI__.event &&
      window.__TAURI__.event.listen) ||
    null;

  if (typeof listenFn === "function") {
    listenFn("feed-refresh-progress", (event) => {
      if (state.isUpdatingFeeds && event && event.payload) {
        applyFeedUpdateProgress(event.payload);
      }
    })
      .then(() => {
        state.hasTauriProgressEvents = true;
      })
      .catch(() => {
        state.hasTauriProgressEvents = false;
      });

    listenFn("db-updated", async () => {
      if (state.isUpdatingFeeds || state.pendingEntryIds.size > 0) {
        return;
      }
      const archiveTabActive = document
        .getElementById("tab-archive")
        ?.classList.contains("active");
      await Promise.all([
        loadSettings(),
        loadFeeds(),
        loadQueries(),
        loadRankings(),
      ]);
      const entryTasks = [loadActiveEntries()];
      if (archiveTabActive) {
        entryTasks.push(loadArchivedEntries());
      } else {
        state.dirtyTabs.archive = true;
      }
      await Promise.all(entryTasks);
      showToast("Live-synced updates from AI Agent / SQLite!", "info");
    });
  }
}

// --- Score Breakdown Visibility Toggle (Global & Per-Entry) ---

const SCORE_BREAKDOWN_STORAGE_KEY = "rss_dr4s_show_score_breakdowns";

function syncScoreToggleButtonsUI() {
  const isShown = Boolean(state.showAllScores);
  document.querySelectorAll(".btn-toggle-all-scores").forEach((btn) => {
    btn.setAttribute("aria-pressed", isShown ? "true" : "false");
    const labelEl = btn.querySelector(".toggle-all-scores-label");
    if (labelEl) {
      labelEl.textContent = isShown ? "Hide All Scores" : "Show All Scores";
    }
  });
}

function setAllScoreBreakdownsVisible(visible, persist = true) {
  const isShown = Boolean(visible);
  state.showAllScores = isShown;
  if (persist) {
    try {
      localStorage.setItem(SCORE_BREAKDOWN_STORAGE_KEY, isShown ? "1" : "0");
    } catch (_e) {
      // Ignore storage errors
    }
  }
  syncScoreToggleButtonsUI();

  document.querySelectorAll(".entry-card").forEach((card) => {
    const breakdown = card.querySelector(".jev-breakdown-wrap");
    const toggleBtn = card.querySelector(".entry-scores-toggle");
    if (breakdown) {
      breakdown.classList.toggle("hidden", !isShown);
    }
    if (toggleBtn) {
      toggleBtn.setAttribute("aria-expanded", isShown ? "true" : "false");
      const labelEl = toggleBtn.querySelector(".entry-scores-toggle-label");
      if (labelEl) {
        labelEl.textContent = isShown ? "Hide Scores" : "Show Scores";
      }
    }
  });
}

function initScoreBreakdownToggle() {
  try {
    const saved = localStorage.getItem(SCORE_BREAKDOWN_STORAGE_KEY);
    if (saved === "0") state.showAllScores = false;
    else if (saved === "1") state.showAllScores = true;
  } catch (_e) {
    // Keep default true
  }
  syncScoreToggleButtonsUI();

  document.querySelectorAll(".btn-toggle-all-scores").forEach((btn) => {
    btn.addEventListener("click", () => {
      setAllScoreBreakdownsVisible(!state.showAllScores, true);
    });
  });

  window.addEventListener("storage", (e) => {
    if (e.key === SCORE_BREAKDOWN_STORAGE_KEY && e.newValue !== null) {
      setAllScoreBreakdownsVisible(e.newValue !== "0", false);
    }
  });
}

// --- Event Listeners Setup ---

function initEventListeners() {
  initAppearanceSettings();
  initScoreBreakdownToggle();
  initAiInfoFrame();
  initTauriLiveSync();

  // Prevent summary toggle when clicking inline checkboxes/inputs inside <summary>
  document.body.addEventListener("click", (e) => {
    const scoresToggle = e.target.closest(".entry-scores-toggle");
    if (scoresToggle) {
      const card = scoresToggle.closest(".entry-main");
      const breakdownEl = card && card.querySelector(".jev-breakdown-wrap");
      if (breakdownEl) {
        const isNowOpen = breakdownEl.classList.toggle("hidden") === false;
        scoresToggle.setAttribute("aria-expanded", isNowOpen ? "true" : "false");
        const labelEl = scoresToggle.querySelector(".entry-scores-toggle-label");
        if (labelEl) {
          labelEl.textContent = isNowOpen ? "Hide Scores" : "Show Scores";
        } else {
          scoresToggle.textContent = isNowOpen ? "Hide Scores" : "Show Scores";
        }
      }
      return;
    }
    const abstractToggle = e.target.closest(".entry-abstract-toggle");
    if (abstractToggle) {
      const card = abstractToggle.closest(".entry-main");
      const textEl = card && card.querySelector(".entry-abstract-text");
      if (textEl) {
        const isNowOpen = textEl.classList.toggle("hidden") === false;
        abstractToggle.setAttribute("aria-expanded", isNowOpen ? "true" : "false");
        const labelEl = abstractToggle.querySelector(".entry-abstract-toggle-label");
        if (labelEl) {
          labelEl.textContent = isNowOpen ? "Hide Abstract" : "Show Abstract";
        } else {
          abstractToggle.textContent = isNowOpen ? "Hide Abstract" : "Show Abstract";
        }
      }
      return;
    }
    if (e.target.closest(".stop-summary-toggle")) {
      e.stopPropagation();
    }
    const extLink = e.target.closest("a.external-article-link");
    if (extLink && getTauriInvoke()) {
      const href = extLink.getAttribute("href");
      if (href && (href.startsWith("http://") || href.startsWith("https://"))) {
        e.preventDefault();
        apiFetch("/api/open-url", {
          method: "POST",
          body: JSON.stringify({ url: href }),
        }).catch(() => {
          window.open(href, "_blank", "noopener,noreferrer");
        });
      }
    }
  });

  // Primary navigation bar (delegated for static tabs + dynamic ranking tabs)
  const mainNav = document.querySelector(".main-nav");
  if (mainNav) {
    mainNav.addEventListener("click", (e) => {
      const btn = e.target.closest(".nav-tab");
      if (!btn) return;
      closeAllJournalDropdowns();

      if (btn.classList.contains("ranking-tab")) {
        const nextId = btn.dataset.rankingId || "default";
        const wasRankedPanel = getCurrentNavTabId() === "tab-ranked";
        const rankingChanged = String(state.activeRankingId) !== String(nextId);
        state.activeRankingId = nextId;
        state.renamingRankingId = null;
        switchTab("tab-ranked");
        renderRankingTabsAndPanel();
        if (state.dirtyTabs.ranked) {
          loadActiveEntries();
        } else if (rankingChanged || !wasRankedPanel) {
          recalculateAndRenderActiveRanking({ refreshRemoteStatsIfFiltered: rankingChanged });
        }
        return;
      }

      const target = btn.dataset.tab;
      if (!target) return;
      switchTab(target);
      if (target === "tab-archive" && state.dirtyTabs.archive) loadArchivedEntries();
      if (target === "tab-feeds" && state.dirtyTabs.feeds) loadFeeds();
      if (target === "tab-queries" && state.dirtyTabs.queries) loadQueries();
    });
  }

  // Feed Update Locked Modal Controls
  const feedUpdateDialog = document.getElementById("feed-update-dialog");
  if (feedUpdateDialog) {
    feedUpdateDialog.addEventListener("cancel", (e) => {
      if (state.isUpdatingFeeds) {
        e.preventDefault();
      }
    });
    feedUpdateDialog.addEventListener("close", () => {
      feedUpdateDialog.returnValue = "";
    });
  }

  document.getElementById("btn-cancel-feed-update")?.addEventListener("click", async () => {
    const cancelBtn = document.getElementById("btn-cancel-feed-update");
    if (cancelBtn) {
      cancelBtn.disabled = true;
      cancelBtn.textContent = "Cancelling…";
    }
    try {
      await apiFetch("/api/feeds/refresh/cancel", { method: "POST" });
    } catch (_err) {
      // Ignore if already finished
    }
  });

  // Auth & generic modal controls
  initBriefPasswordPeek(1500);
  const authDialog = document.getElementById("auth-dialog");
  if (authDialog) {
    authDialog.addEventListener("close", () => {
      maskAllPeekPasswords();
      authDialog.returnValue = "";
    });
  }
  const exportDialog = document.getElementById("export-toml-dialog");
  if (exportDialog) {
    exportDialog.addEventListener("close", () => {
      exportDialog.returnValue = "";
    });
  }
  const conflictDialog = document.getElementById("import-conflict-dialog");
  if (conflictDialog) {
    conflictDialog.addEventListener("cancel", (e) => {
      e.preventDefault();
      cancelTomlImportFlow(false);
    });
    conflictDialog.addEventListener("close", () => {
      conflictDialog.returnValue = "";
    });
  }

  if (!("closedBy" in HTMLDialogElement.prototype)) {
    const isOutsideDialog = (e, dlg) => {
      const r = dlg.getBoundingClientRect();
      return e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom;
    };
    document.querySelectorAll('dialog[closedby="any"]').forEach((dlg) => {
      let pressedOutside = false;
      dlg.addEventListener("pointerdown", (e) => {
        pressedOutside = isOutsideDialog(e, dlg);
      });
      dlg.addEventListener("pointerup", (e) => {
        if (pressedOutside && isOutsideDialog(e, dlg)) {
          dlg.close();
        }
      });
    });
  }

  // TOML Export & Import Triggers + Dialog Controls
  document.querySelectorAll(".btn-export-toml").forEach((btn) => {
    btn.addEventListener("click", openExportTomlDialog);
  });

  const tomlFileInput = document.getElementById("toml-import-file-input");
  document.querySelectorAll(".btn-import-toml").forEach((btn) => {
    btn.addEventListener("click", () => {
      if (tomlFileInput) {
        tomlFileInput.value = "";
        tomlFileInput.click();
      }
    });
  });

  if (tomlFileInput) {
    tomlFileInput.addEventListener("change", async () => {
      const file = tomlFileInput.files && tomlFileInput.files[0];
      tomlFileInput.value = "";
      if (!file) return;
      try {
        const text = await file.text();
        await startTomlImportFlow(text);
      } catch (err) {
        showToast(err.message || "Could not read selected TOML file.", "error");
      }
    });
  }

  document.getElementById("btn-close-export-dialog")?.addEventListener("click", () => {
    document.getElementById("export-toml-dialog")?.close();
  });

  document.getElementById("export-toml-path-form")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    const pathInp = document.getElementById("export-toml-path-input");
    const targetPath = (pathInp ? pathInp.value : "").trim();
    if (!targetPath) return;
    try {
      const res = await apiFetch("/api/config/export-file", {
        method: "POST",
        body: JSON.stringify({ path: targetPath }),
      });
      const rkCount = Number(res.rankings_count || 0);
      const rkPart = rkCount > 0 ? ` & ${rkCount} ranking(s)` : "";
      showToast(
        `Exported ${res.feeds_count} feed(s) & ${res.rules_count} rule(s)${rkPart} to ${res.path}`,
        "success"
      );
      document.getElementById("export-toml-dialog")?.close();
    } catch (err) {
      showToast(err.message || "Failed to save TOML file.", "error");
    }
  });

  document.getElementById("btn-download-toml-blob")?.addEventListener("click", downloadExportTomlViaBrowser);

  document.getElementById("btn-copy-toml-text")?.addEventListener("click", async () => {
    if (!state.exportTomlText) return;
    try {
      await navigator.clipboard.writeText(state.exportTomlText);
      showToast("Copied TOML configuration to clipboard!", "success");
    } catch (_err) {
      showToast("Could not access clipboard; you can select text in the preview below.", "info");
    }
  });

  document.getElementById("btn-conflict-yes")?.addEventListener("click", async () => {
    const flow = state.importFlow;
    if (!flow) return;
    const current = flow.conflicts[flow.index];
    if (current) {
      if (current.kind === "feed") flow.overrideFeedUrls.add(current.key);
      else if (current.kind === "ranking") flow.overrideRankingNames.add(current.key);
      else flow.overrideRuleNames.add(current.key);
    }
    flow.index += 1;
    if (flow.index >= flow.conflicts.length) {
      await finishTomlImportFlow(false);
    } else {
      renderCurrentImportConflict();
    }
  });

  document.getElementById("btn-conflict-no")?.addEventListener("click", async () => {
    const flow = state.importFlow;
    if (!flow) return;
    flow.index += 1;
    if (flow.index >= flow.conflicts.length) {
      await finishTomlImportFlow(false);
    } else {
      renderCurrentImportConflict();
    }
  });

  document.getElementById("btn-conflict-override-all")?.addEventListener("click", async () => {
    await finishTomlImportFlow(true);
  });

  document.getElementById("btn-conflict-cancel")?.addEventListener("click", () => {
    cancelTomlImportFlow(false);
  });

  document.getElementById("btn-close-conflict-dialog")?.addEventListener("click", () => {
    cancelTomlImportFlow(false);
  });

  document.getElementById("btn-open-auth").addEventListener("click", () => openAuthModal(false));
  document.getElementById("btn-close-auth").addEventListener("click", () => {
    document.getElementById("auth-dialog").close();
  });
  document.getElementById("btn-switch-to-setup").addEventListener("click", () => openAuthModal(true));
  document.getElementById("btn-replace-key").addEventListener("click", () => openAuthModal(true));
  document.getElementById("btn-back-to-unlock").addEventListener("click", () => openAuthModal(false));

  const unlockPwdInput = document.getElementById("unlock-password-input");
  if (unlockPwdInput) {
    unlockPwdInput.addEventListener("input", () => {
      if (unlockPwdInput.getAttribute("aria-invalid") === "true") {
        setUnlockError("");
      }
    });
  }

  document.getElementById("auth-unlock-form").addEventListener("submit", async (e) => {
    e.preventDefault();
    const pwdInput = document.getElementById("unlock-password-input");
    const password = pwdInput.value;
    setUnlockError("");
    maskAllPeekPasswords();
    try {
      const data = await apiFetch("/api/auth/unlock", {
        method: "POST",
        body: JSON.stringify({ password }),
      });
      state.auth = { ...state.auth, ...data };
      updateAuthUI();
      document.getElementById("auth-dialog").close();
      showToast(
        `${state.auth.active_provider_name || "AI Provider"} API key unlocked in memory!`,
        "success"
      );
    } catch (err) {
      pwdInput.value = "";
      setUnlockError(err.message || "Incorrect password.");
      pwdInput.focus();
    }
  });

  const setupProvSelect = document.getElementById("setup-provider-select");
  if (setupProvSelect) {
    setupProvSelect.addEventListener("change", () => {
      syncSetupModalProvider(setupProvSelect.value, true);
    });
  }

  const authOpenPortalBtn = document.getElementById("btn-auth-open-portal");
  if (authOpenPortalBtn) {
    authOpenPortalBtn.addEventListener("click", () => {
      const selId = document.getElementById("setup-provider-select")?.value || state.settings.ai_provider || "openrouter";
      const customLink = (document.getElementById("setup-custom-portal-url")?.value || "").trim();
      const url = customLink || getResolvedPortalUrl(selId);
      openExternalUrl(url);
    });
  }

  const unlockedOpenPortalBtn = document.getElementById("btn-unlocked-open-portal");
  if (unlockedOpenPortalBtn) {
    unlockedOpenPortalBtn.addEventListener("click", () => {
      const url = state.auth.portal_url || getResolvedPortalUrl(state.auth.active_provider_id);
      openExternalUrl(url);
    });
  }

  const headerPortalBtn = document.getElementById("btn-header-provider-link");
  if (headerPortalBtn) {
    headerPortalBtn.addEventListener("click", () => {
      const url = state.auth.portal_url || getResolvedPortalUrl(state.auth.active_provider_id);
      if (url) {
        openExternalUrl(url);
      } else {
        switchTab("tab-settings");
        showToast("Set a General Link for your Custom Provider in Settings.", "info");
      }
    });
  }

  document.getElementById("auth-setup-form").addEventListener("submit", async (e) => {
    e.preventDefault();
    const provider_id =
      document.getElementById("setup-provider-select")?.value ||
      state.settings.ai_provider ||
      "openrouter";
    const spec = findProviderSpec(provider_id);
    const provider_api_url = (document.getElementById("setup-provider-api-url")?.value || "").trim();
    const jev_model = (document.getElementById("setup-jev-model")?.value || "").trim();
    const api_key = document.getElementById("setup-apikey-input").value.trim();
    const password = document.getElementById("setup-password-input").value;
    const custom_provider_name = (document.getElementById("setup-custom-name")?.value || "").trim();
    const custom_portal_url = (document.getElementById("setup-custom-portal-url")?.value || "").trim();

    const payload = {
      provider_id,
      provider_api_url,
      provider_wire_format: spec.wire_format || "systemone",
      jev_model,
      api_key,
      password,
    };
    if (provider_id === "custom" || custom_provider_name) {
      payload.custom_provider_name = custom_provider_name;
    }
    if (provider_id === "custom" || custom_portal_url) {
      payload.custom_portal_url = custom_portal_url;
    }

    setSetupAuthError("");
    try {
      const data = await apiFetch("/api/auth/setup", {
        method: "POST",
        body: JSON.stringify(payload),
      });
      state.auth = { ...state.auth, ...data };
      updateAuthUI();
      await loadSettings();
      document.getElementById("auth-dialog").close();
      showToast(
        `${state.auth.active_provider_name || "Provider"} configured & unlocked for this session!`,
        "success"
      );
    } catch (err) {
      setSetupAuthError(err.message || "Failed to save encrypted API key.");
    }
  });

  document.getElementById("btn-lock-session").addEventListener("click", async () => {
    const data = await apiFetch("/api/auth/lock", { method: "POST" });
    state.auth = { ...state.auth, ...data };
    updateAuthUI();
    document.getElementById("auth-dialog").close();
    showToast("API key cleared from memory.", "info");
  });

  // Refresh feeds (New Only) & Score Unscored Active (Locked Modal + Live Progress Bar)
  async function triggerFeedRefresh(evaluateUnscoredActive = false) {
    if (state.isUpdatingFeeds) return;

    const refreshBtn = document.getElementById("btn-refresh-feeds");
    const scoreBtn = document.getElementById("btn-score-unscored");
    const activeBtn = evaluateUnscoredActive ? scoreBtn : refreshBtn;
    const origText = activeBtn ? activeBtn.textContent : "";

    state.isUpdatingFeeds = true;
    if (refreshBtn) refreshBtn.disabled = true;
    if (scoreBtn) scoreBtn.disabled = true;
    if (activeBtn) activeBtn.textContent = "⏳ Updating…";

    openFeedUpdateModal(evaluateUnscoredActive);

    let pollTimer = null;
    if (!state.hasTauriProgressEvents) {
      pollTimer = setInterval(async () => {
        if (!state.isUpdatingFeeds) return;
        try {
          const p = await apiFetch("/api/feeds/refresh/progress");
          if (state.isUpdatingFeeds && p) {
            applyFeedUpdateProgress(p);
          }
        } catch (_err) {
          // Ignore transient poll errors
        }
      }, 220);
    }

    try {
      const res = await apiFetch("/api/feeds/refresh", {
        method: "POST",
        body: JSON.stringify({ evaluate_unscored_active: evaluateUnscoredActive }),
      });

      if (pollTimer) {
        clearInterval(pollTimer);
        pollTimer = null;
      }

      updateCountsUI(res.counts);
      state.dirtyTabs.archive = true;

      // Load settled Ranked Feed & Feeds once while modal is still locking the view
      await Promise.all([loadActiveEntries(), loadFeeds()]);

      const banner = document.getElementById("refresh-summary-banner");
      if (banner) {
        banner.classList.remove("hidden");
        const enrichedNote =
          res.abstracts_enriched && res.abstracts_enriched > 0
            ? `, ${res.abstracts_enriched} abstract(s) enriched`
            : "";
        const cancelledNote = res.cancelled ? " (Stopped early by user)" : "";
        banner.textContent = `Fetched ${res.feeds_fetched} feeds: ${res.newly_inserted} new entries discovered${enrichedNote}, ${res.skipped_known} remembered entries skipped, ${res.entries_evaluated} evaluated by decision model.${cancelledNote}`;
      }

      if (res.cancelled) {
        showToast(
          `Update stopped (${res.newly_inserted} new saved, ${res.entries_evaluated} ranked).`,
          "info"
        );
      } else if (res.evaluation_errors && res.evaluation_errors.length > 0) {
        showToast(res.evaluation_errors[0].error, "error");
      } else {
        showToast(
          `Feed update complete (${res.newly_inserted} new, ${res.entries_evaluated} ranked).`,
          "success"
        );
      }
    } catch (err) {
      showToast(err.message, "error");
    } finally {
      if (pollTimer) clearInterval(pollTimer);
      state.isUpdatingFeeds = false;
      closeFeedUpdateModal();
      if (refreshBtn) refreshBtn.disabled = false;
      if (scoreBtn) scoreBtn.disabled = false;
      if (activeBtn) activeBtn.textContent = origText;
    }
  }

  document.getElementById("btn-refresh-feeds").addEventListener("click", () => triggerFeedRefresh(false));
  document.getElementById("btn-score-unscored").addEventListener("click", () => triggerFeedRefresh(true));

  // --- Multi-Ranking Tabs (in Main Nav) & Subset Panel Controls ---
  const rankingTabsList = document.getElementById("ranking-tabs-list");
  const newRankingBtn = document.getElementById("btn-toggle-new-ranking");
  const newRankingForm = document.getElementById("new-ranking-form");
  const newRankingQueriesGrid = document.getElementById("new-ranking-queries-grid");
  const activeRankingPanel = document.getElementById("active-ranking-panel");

  if (rankingTabsList) {
    rankingTabsList.addEventListener("keydown", (e) => {
      if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(e.key)) return;
      const tabs = Array.from(rankingTabsList.querySelectorAll(".ranking-tab"));
      if (tabs.length <= 1) return;
      const currentIdx = tabs.indexOf(document.activeElement);
      if (currentIdx === -1) return;
      e.preventDefault();
      let nextIdx = currentIdx;
      if (e.key === "ArrowRight") nextIdx = (currentIdx + 1) % tabs.length;
      else if (e.key === "ArrowLeft") nextIdx = (currentIdx - 1 + tabs.length) % tabs.length;
      else if (e.key === "Home") nextIdx = 0;
      else if (e.key === "End") nextIdx = tabs.length - 1;
      const targetTab = tabs[nextIdx];
      if (targetTab) {
        const nextId = targetTab.dataset.rankingId || "default";
        state.activeRankingId = nextId;
        state.renamingRankingId = null;
        switchTab("tab-ranked");
        renderRankingTabsAndPanel();
        if (state.dirtyTabs.ranked) {
          loadActiveEntries();
        } else {
          recalculateAndRenderActiveRanking({ refreshRemoteStatsIfFiltered: true });
        }
      }
    });
  }

  newRankingBtn?.addEventListener("click", () => {
    if (!newRankingForm) return;
    closeAllJournalDropdowns();
    const wasOnRanked = getCurrentNavTabId() === "tab-ranked";
    if (!wasOnRanked) {
      switchTab("tab-ranked");
      renderRankingTabsAndPanel();
      if (state.dirtyTabs.ranked) {
        loadActiveEntries();
      }
      newRankingForm.classList.remove("hidden");
    } else {
      newRankingForm.classList.toggle("hidden");
    }
    const isNowVisible = !newRankingForm.classList.contains("hidden");
    newRankingBtn.setAttribute("aria-expanded", isNowVisible ? "true" : "false");
    if (isNowVisible) {
      document.getElementById("new-ranking-name").value = "";
      renderNewRankingQueriesGrid(true);
      document.getElementById("new-ranking-name")?.focus();
    }
  });

  document.getElementById("btn-cancel-new-ranking")?.addEventListener("click", () => {
    newRankingForm?.classList.add("hidden");
    newRankingBtn?.setAttribute("aria-expanded", "false");
  });

  document.getElementById("btn-new-ranking-select-all")?.addEventListener("click", () => {
    newRankingQueriesGrid?.querySelectorAll(".ranking-query-cb").forEach((cb) => {
      cb.checked = true;
      cb.closest(".ranking-query-chip")?.classList.add("is-selected");
    });
  });

  document.getElementById("btn-new-ranking-select-none")?.addEventListener("click", () => {
    newRankingQueriesGrid?.querySelectorAll(".ranking-query-cb").forEach((cb) => {
      cb.checked = false;
      cb.closest(".ranking-query-chip")?.classList.remove("is-selected");
    });
  });

  newRankingQueriesGrid?.addEventListener("change", (e) => {
    const cb = e.target.closest(".ranking-query-cb");
    if (!cb) return;
    cb.closest(".ranking-query-chip")?.classList.toggle("is-selected", cb.checked);
  });

  newRankingForm?.addEventListener("submit", async (e) => {
    e.preventDefault();
    const name = (document.getElementById("new-ranking-name")?.value || "").trim();
    if (!name) return;
    const query_ids = Array.from(
      newRankingQueriesGrid?.querySelectorAll(".ranking-query-cb:checked") || []
    ).map((cb) => Number(cb.value));

    try {
      const res = await apiFetch("/api/rankings", {
        method: "POST",
        body: JSON.stringify({ name, query_ids }),
      });
      if (res && res.counts) {
        updateCountsUI(res.counts);
      }
      if (res && res.ranking) {
        state.rankings.push(res.ranking);
        if (!res.counts) {
          state.counts.rankings = state.rankings.length;
        }
        state.activeRankingId = String(res.ranking.id);
        state.rankingSubsetExpanded = true;
        state.renamingRankingId = null;
      } else {
        await loadRankings();
      }
      newRankingForm.reset();
      newRankingForm.classList.add("hidden");
      newRankingBtn?.setAttribute("aria-expanded", "false");
      switchTab("tab-ranked");
      renderRankingTabsAndPanel();
      const createdBtn = rankingTabsList?.querySelector(
        `.ranking-tab[data-ranking-id="${CSS.escape ? CSS.escape(String(state.activeRankingId)) : state.activeRankingId}"]`
      );
      if (createdBtn && typeof createdBtn.scrollIntoView === "function") {
        createdBtn.scrollIntoView({ block: "nearest", inline: "nearest" });
      }
      recalculateAndRenderActiveRanking({ refreshRemoteStatsIfFiltered: true });
      showToast(`Created ranking tab "${name}" — papers re-ranked on the fly!`, "success");
    } catch (err) {
      showToast(err.message || "Failed to create ranking tab.", "error");
    }
  });

  if (activeRankingPanel) {
    activeRankingPanel.addEventListener("change", (e) => {
      const cb = e.target.closest(".ranking-query-cb");
      if (!cb) return;
      const activeRk = getActiveRanking();
      if (!activeRk) return;
      const nextIds = Array.from(
        activeRankingPanel.querySelectorAll(".ranking-query-cb:checked")
      ).map((inp) => Number(inp.value));
      const allCheckedOnDefault =
        Boolean(activeRk.is_default) &&
        state.queries.length > 0 &&
        nextIds.length === state.queries.length;
      persistActiveRankingQueryIds(activeRk.id, nextIds, {
        useAllQueries: allCheckedOnDefault,
      });
    });

    activeRankingPanel.addEventListener("dblclick", (e) => {
      if (!e.target.closest(".ranking-title-editable")) return;
      const activeRk = getActiveRanking();
      if (!activeRk) return;
      state.renamingRankingId = String(activeRk.id);
      renderRankingTabsAndPanel();
      const inp = document.getElementById("rename-ranking-input");
      if (inp) {
        inp.focus();
        inp.select();
      }
    });

    activeRankingPanel.addEventListener("keydown", (e) => {
      if (
        e.key === "Escape" &&
        !e.isComposing &&
        e.keyCode !== 229 &&
        e.target.id === "rename-ranking-input"
      ) {
        e.preventDefault();
        state.renamingRankingId = null;
        renderRankingTabsAndPanel();
      }
    });

    activeRankingPanel.addEventListener("click", async (e) => {
      const activeRk = getActiveRanking();
      if (!activeRk) return;

      if (e.target.closest("#btn-active-ranking-select-all")) {
        const allIds = state.queries.map((q) => Number(q.id));
        persistActiveRankingQueryIds(activeRk.id, allIds, {
          useAllQueries: Boolean(activeRk.is_default),
        });
        return;
      }

      if (e.target.closest("#btn-active-ranking-select-none")) {
        persistActiveRankingQueryIds(activeRk.id, [], { useAllQueries: false });
        return;
      }

      if (e.target.closest("#btn-toggle-ranking-subset")) {
        state.rankingSubsetExpanded = !state.rankingSubsetExpanded;
        renderRankingTabsAndPanel();
        return;
      }

      if (e.target.closest("#btn-start-rename-ranking")) {
        state.renamingRankingId = String(activeRk.id);
        renderRankingTabsAndPanel();
        const inp = document.getElementById("rename-ranking-input");
        if (inp) {
          inp.focus();
          inp.select();
        }
        return;
      }

      if (e.target.closest("#btn-cancel-rename-ranking")) {
        state.renamingRankingId = null;
        renderRankingTabsAndPanel();
        return;
      }

      if (e.target.closest("#btn-reset-default-ranking")) {
        try {
          const res = await apiFetch("/api/rankings/default", {
            method: "PUT",
            body: JSON.stringify({ reset: true }),
          });
          rankingMutationState.delete("default");
          if (res && res.ranking) {
            state.defaultRanking = {
              ...res.ranking,
              id: "default",
              is_default: true,
            };
          } else {
            await loadRankings();
          }
          state.renamingRankingId = null;
          renderRankingTabsAndPanel();
          recalculateAndRenderActiveRanking({ refreshRemoteStatsIfFiltered: true });
          showToast(`Reset primary ranking to "${state.defaultRanking.name}".`, "success");
        } catch (err) {
          showToast(err.message || "Failed to reset primary ranking.", "error");
        }
        return;
      }

      if (e.target.closest("#btn-delete-active-ranking")) {
        const rkName = activeRk.name;
        if (activeRk.is_default) {
          try {
            const res = await apiFetch("/api/rankings/default", { method: "DELETE" });
            rankingMutationState.delete("default");
            if (res && res.default_ranking) {
              state.defaultRanking = {
                ...res.default_ranking,
                id: "default",
                is_default: true,
              };
            }
            if (res && Array.isArray(res.rankings)) {
              state.rankings = res.rankings;
            }
            if (res && res.counts) {
              updateCountsUI(res.counts);
            } else {
              state.counts.rankings = state.rankings.length;
            }
            state.activeRankingId = "default";
            state.renamingRankingId = null;
            renderRankingTabsAndPanel();
            recalculateAndRenderActiveRanking({ refreshRemoteStatsIfFiltered: true });
            showToast(
              `Removed "${rkName}" — "${state.defaultRanking.name}" is now the primary ranking.`,
              "info"
            );
          } catch (err) {
            showToast(err.message || "Failed to delete ranking tab.", "error");
          }
          return;
        }

        const rkId = Number(activeRk.id);
        try {
          const res = await apiFetch(`/api/rankings/${rkId}`, { method: "DELETE" });
          rankingMutationState.delete(String(rkId));
          state.rankings = state.rankings.filter((r) => Number(r.id) !== rkId);
          if (res && res.counts) {
            updateCountsUI(res.counts);
          } else {
            state.counts.rankings = state.rankings.length;
          }
          state.activeRankingId = "default";
          state.renamingRankingId = null;
          renderRankingTabsAndPanel();
          recalculateAndRenderActiveRanking({ refreshRemoteStatsIfFiltered: true });
          showToast(`Removed ranking tab "${rkName}".`, "info");
        } catch (err) {
          showToast(err.message || "Failed to delete ranking tab.", "error");
        }
      }
    });

    activeRankingPanel.addEventListener("submit", async (e) => {
      const form = e.target.closest("#rename-ranking-inline-form");
      if (!form) return;
      e.preventDefault();
      const rawId = String(form.dataset.id || "");
      const nextName = (document.getElementById("rename-ranking-input")?.value || "").trim();
      if (!nextName) return;
      try {
        if (rawId === "default") {
          const res = await apiFetch("/api/rankings/default", {
            method: "PUT",
            body: JSON.stringify({ name: nextName }),
          });
          if (res && res.ranking) {
            state.defaultRanking = {
              ...res.ranking,
              id: "default",
              is_default: true,
            };
          } else {
            await loadRankings();
          }
        } else {
          const rkId = Number(rawId);
          const res = await apiFetch(`/api/rankings/${rkId}`, {
            method: "PUT",
            body: JSON.stringify({ name: nextName }),
          });
          if (res && res.ranking) {
            const idx = state.rankings.findIndex((r) => Number(r.id) === rkId);
            if (idx !== -1) {
              state.rankings[idx] = {
                ...state.rankings[idx],
                name: res.ranking.name,
              };
            }
          } else {
            await loadRankings();
          }
        }
        state.renamingRankingId = null;
        renderRankingTabsAndPanel();
        showToast(`Renamed ranking tab to "${nextName}".`, "success");
      } catch (err) {
        showToast(err.message || "Failed to rename ranking tab.", "error");
      }
    });
  }

  // Reset All Entries (Active + Archived)
  const resetAllBtn = document.getElementById("btn-reset-all");
  if (resetAllBtn) {
    resetAllBtn.addEventListener("click", async () => {
      const total = Number(state.counts.total_remembered_entries || 0);
      const confirmed = window.confirm(
        `Are you sure you want to RESET ALL ${total} RSS entries (both active and archived)?\n\n` +
          `This will wipe your entire RSS memory blank so all articles will be re-read and re-evaluated with your decision model on the next update.`
      );
      if (!confirmed) return;

      resetAllBtn.disabled = true;
      try {
        const res = await apiFetch("/api/entries/reset-all", { method: "POST" });
        state.allActiveEntries = [];
        updateCountsUI(res.counts);
        const banner = document.getElementById("refresh-summary-banner");
        if (banner) {
          banner.classList.add("hidden");
          banner.textContent = "";
        }
        await Promise.all([loadActiveEntries(), loadArchivedEntries(), loadFeeds()]);
        showToast(
          `Reset complete: removed ${res.deleted_count} RSS entries. Ready to re-fetch and re-score from scratch.`,
          "info"
        );
      } catch (err) {
        showToast(err.message, "error");
      } finally {
        resetAllBtn.disabled = false;
      }
    });
  }

  // Search & Journal Multi-Select Filters (debounced input for smooth INP)
  document
    .getElementById("active-search-input")
    .addEventListener("input", debounce(() => loadActiveEntries(), 140));
  document
    .getElementById("archive-search-input")
    .addEventListener("input", debounce(() => loadArchivedEntries(), 140));
  initJournalMultiselect("active");
  initJournalMultiselect("archive");

  document.addEventListener("pointerdown", (e) => {
    ["active", "archive"].forEach((scope) => {
      const cfg = getJournalFilterConfig(scope);
      if (cfg.panel && !cfg.panel.classList.contains("hidden") && cfg.wrapper && !cfg.wrapper.contains(e.target)) {
        cfg.panel.classList.add("hidden");
        cfg.triggerBtn?.setAttribute("aria-expanded", "false");
      }
    });
  });

  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape") {
      ["active", "archive"].forEach((scope) => {
        const cfg = getJournalFilterConfig(scope);
        if (cfg.panel && !cfg.panel.classList.contains("hidden")) {
          cfg.panel.classList.add("hidden");
          cfg.triggerBtn?.setAttribute("aria-expanded", "false");
          cfg.triggerBtn?.focus();
        }
      });
    }
  });

  // Bulk Archive Below Threshold (Optimistic Instant Removal Across All Rankings + Background Persist)
  const bulkThresholdInput = document.getElementById("bulk-threshold-input");
  if (bulkThresholdInput) {
    bulkThresholdInput.addEventListener("input", () => {
      renderJournalFilterOptions("active");
      renderJournalFilterOptions("archive");
    });
  }

  document.getElementById("btn-archive-below").addEventListener("click", () => {
    const thresh = Number(document.getElementById("bulk-threshold-input").value || 0);
    const matchingEntries = state.activeEntries.filter(
      (e) =>
        e.is_scored &&
        Number(e.relevance_pct) < thresh &&
        !state.pendingEntryIds.has(Number(e.id))
    );
    if (matchingEntries.length === 0) {
      showToast(`No scored active entries below ${thresh}%.`, "info");
      return;
    }

    const toArchiveIds = matchingEntries.map((e) => Number(e.id));
    const toArchiveSet = new Set(toArchiveIds);
    for (const id of toArchiveIds) {
      state.pendingEntryIds.add(id);
    }

    // Immediate optimistic DOM & state update (removes from ALL ranking lists)
    state.allActiveEntries = state.allActiveEntries.filter((e) => !toArchiveSet.has(Number(e.id)));
    state.activeEntries = state.activeEntries.filter((e) => !toArchiveSet.has(Number(e.id)));
    const container = document.getElementById("active-entries-list");
    if (container) {
      if (state.activeEntries.length === 0) {
        renderEntriesEmptyState("active");
      } else {
        for (const id of toArchiveIds) {
          container.querySelector(`.entry-card[data-entry-id="${id}"]`)?.remove();
        }
      }
    }

    const countDelta = toArchiveIds.length;
    const nextActive = Math.max(0, Number(state.counts.active_entries || 0) - countDelta);
    const nextArchived = Number(state.counts.archived_entries || 0) + countDelta;
    updateCountsUI({
      active_entries: nextActive,
      archived_entries: nextArchived,
      total_remembered_entries: nextActive + nextArchived,
    });
    adjustLocalFeedStatsForEntries(matchingEntries, "active");
    state.dirtyTabs.archive = true;
    state.dirtyTabs.feeds = true;
    showToast(`Archived ${countDelta} entries below ${thresh}%.`, "success");

    // Persist in background; reconcile counts when pending mutations settle or restore on error
    apiFetch("/api/entries/archive-bulk", {
      method: "POST",
      body: JSON.stringify({ entry_ids: toArchiveIds }),
    })
      .then((res) => {
        for (const id of toArchiveIds) state.pendingEntryIds.delete(id);
        if (state.pendingEntryIds.size === 0 && res && res.counts) {
          updateCountsUI(res.counts);
        }
      })
      .catch(async (err) => {
        for (const id of toArchiveIds) state.pendingEntryIds.delete(id);
        showToast(err.message || "Bulk archive failed — restoring entries.", "error");
        await Promise.all([loadActiveEntries(), loadFeeds()]);
      });
  });

  function optimisticMoveSingleEntry(id, fromScope, triggerBtn) {
    if (state.pendingEntryIds.has(id)) return;
    const isArchiving = fromScope === "active";
    const sourceList = isArchiving ? state.activeEntries : state.archivedEntries;
    const idx = sourceList.findIndex((e) => Number(e.id) === id);
    const entry = idx !== -1 ? sourceList[idx] : null;

    state.pendingEntryIds.add(id);

    const container = document.getElementById(
      isArchiving ? "active-entries-list" : "archived-entries-list"
    );
    const cardEl = container?.querySelector(`.entry-card[data-entry-id="${id}"]`);
    const shouldMoveKeyboardFocus = Boolean(
      cardEl && cardEl.contains(document.activeElement) && triggerBtn?.matches(":focus-visible")
    );
    const btnSelector = isArchiving ? ".btn-archive-entry" : ".btn-unarchive-entry";
    let nextFocusEl = null;
    if (shouldMoveKeyboardFocus && cardEl) {
      const nextCard = cardEl.nextElementSibling || cardEl.previousElementSibling;
      nextFocusEl =
        nextCard?.querySelector(btnSelector) ||
        document.getElementById(isArchiving ? "btn-refresh-feeds" : "archive-search-input");
    }

    if (idx !== -1) {
      sourceList.splice(idx, 1);
    }
    if (isArchiving) {
      state.allActiveEntries = state.allActiveEntries.filter((e) => Number(e.id) !== id);
    }
    if (cardEl) {
      cardEl.remove();
    }
    if (sourceList.length === 0) {
      renderEntriesEmptyState(fromScope);
    }
    if (nextFocusEl) {
      nextFocusEl.focus();
    }

    const nextActive = isArchiving
      ? Math.max(0, Number(state.counts.active_entries || 0) - 1)
      : Number(state.counts.active_entries || 0) + 1;
    const nextArchived = isArchiving
      ? Number(state.counts.archived_entries || 0) + 1
      : Math.max(0, Number(state.counts.archived_entries || 0) - 1);
    updateCountsUI({
      active_entries: nextActive,
      archived_entries: nextArchived,
      total_remembered_entries: nextActive + nextArchived,
    });

    if (entry) {
      adjustLocalFeedStatsForEntries([entry], fromScope);
    }
    if (isArchiving) {
      state.dirtyTabs.archive = true;
    } else {
      state.dirtyTabs.ranked = true;
    }
    state.dirtyTabs.feeds = true;

    showCoalescedEntryToast(isArchiving ? "archive" : "unarchive", 1);

    const endpoint = isArchiving
      ? `/api/entries/${id}/archive`
      : `/api/entries/${id}/unarchive`;
    apiFetch(endpoint, { method: "POST" })
      .then((res) => {
        state.pendingEntryIds.delete(id);
        if (state.pendingEntryIds.size === 0 && res && res.counts) {
          updateCountsUI(res.counts);
        }
      })
      .catch(async (err) => {
        state.pendingEntryIds.delete(id);
        showToast(
          err.message || `Failed to ${isArchiving ? "archive" : "unarchive"} entry — restoring.`,
          "error"
        );
        if (isArchiving) {
          await Promise.all([loadActiveEntries(), loadFeeds()]);
        } else {
          await Promise.all([loadArchivedEntries(), loadFeeds()]);
        }
      });
  }

  // Delegated click handlers for Active & Archived entry lists
  document.body.addEventListener("click", (e) => {
    const archiveBtn = e.target.closest(".btn-archive-entry");
    if (archiveBtn) {
      const id = Number(archiveBtn.dataset.id);
      optimisticMoveSingleEntry(id, "active", archiveBtn);
      return;
    }

    const unarchiveBtn = e.target.closest(".btn-unarchive-entry");
    if (unarchiveBtn) {
      const id = Number(unarchiveBtn.dataset.id);
      optimisticMoveSingleEntry(id, "archive", unarchiveBtn);
      return;
    }

    const sendTesterBtn = e.target.closest(".btn-send-to-tester");
    if (sendTesterBtn) {
      const id = Number(sendTesterBtn.dataset.id);
      const isArch = sendTesterBtn.dataset.archived === "1";
      const list = isArch ? state.archivedEntries : state.activeEntries;
      const entry = list.find((item) => item.id === id);
      if (entry) {
        switchTab("tab-queries");
        document.getElementById("tester-entry-title").value = entry.title || "";
        const authorsInp = document.getElementById("tester-entry-authors");
        if (authorsInp) authorsInp.value = entry.authors || "";
        document.getElementById("tester-entry-summary").value = entry.summary || "";
        showToast("Loaded entry into Individual Query Tester.", "info");
      }
      return;
    }

    const previewEntryTesterBtn = e.target.closest(".btn-use-preview-entry");
    if (previewEntryTesterBtn) {
      switchTab("tab-queries");
      document.getElementById("tester-entry-title").value = previewEntryTesterBtn.dataset.title || "";
      const authorsInp = document.getElementById("tester-entry-authors");
      if (authorsInp) authorsInp.value = previewEntryTesterBtn.dataset.authors || "";
      document.getElementById("tester-entry-summary").value = previewEntryTesterBtn.dataset.summary || "";
      showToast("Loaded preview entry into Individual Query Tester.", "info");
      return;
    }
  });

  // --- RSS Feeds Tab Controls ---
  const newFeedForm = document.getElementById("new-feed-form");
  document.getElementById("btn-toggle-new-feed").addEventListener("click", () => {
    newFeedForm.classList.toggle("hidden");
  });
  document.getElementById("btn-cancel-new-feed").addEventListener("click", () => {
    newFeedForm.classList.add("hidden");
  });

  document.getElementById("btn-preview-new-feed").addEventListener("click", async () => {
    const url = document.getElementById("new-feed-url").value.trim();
    if (!url) {
      showToast("Enter a feed URL to test.", "error");
      return;
    }
    const box = document.getElementById("new-feed-preview-box");
    box.classList.remove("hidden");
    box.innerHTML = `<p class="muted-label">⏳ Fetching and parsing RSS feed...</p>`;
    try {
      const data = await apiFetch("/api/feeds/test", {
        method: "POST",
        body: JSON.stringify({ url, max_entries: 10 }),
      });
      const titleInput = document.getElementById("new-feed-title");
      if (!titleInput.value.trim() && data.feed_title) {
        titleInput.value = data.feed_title;
      }
      box.innerHTML = renderFeedPreviewHtml(data);
    } catch (err) {
      box.innerHTML = `<p style="color:var(--danger)">${escapeHtml(err.message)}</p>`;
    }
  });

  newFeedForm.addEventListener("submit", async (e) => {
    e.preventDefault();
    const title = document.getElementById("new-feed-title").value.trim();
    const url = document.getElementById("new-feed-url").value.trim();
    const category = document.getElementById("new-feed-category").value.trim() || "General";
    const tags = parseTagsInput(document.getElementById("new-feed-tags")?.value || "");
    try {
      await apiFetch("/api/feeds", {
        method: "POST",
        body: JSON.stringify({ title, url, category, tags, enabled: true }),
      });
      newFeedForm.reset();
      newFeedForm.classList.add("hidden");
      document.getElementById("new-feed-preview-box").classList.add("hidden");
      await loadFeeds();
      await loadSettings();
      showToast("Added RSS feed!", "success");
    } catch (err) {
      showToast(err.message, "error");
    }
  });

  // Delegated events inside Expandable Feeds List
  const feedsListEl = document.getElementById("feeds-expandable-list");
  feedsListEl.addEventListener("change", async (e) => {
    if (e.target.classList.contains("feed-enable-toggle")) {
      const id = Number(e.target.dataset.id);
      const enabled = e.target.checked;
      await apiFetch(`/api/feeds/${id}`, {
        method: "PUT",
        body: JSON.stringify({ enabled }),
      });
      await loadFeeds();
      showToast(`Feed ${enabled ? "enabled" : "disabled"}.`, "info");
    }
  });

  feedsListEl.addEventListener("click", async (e) => {
    const testBtn = e.target.closest(".btn-test-existing-feed");
    if (testBtn) {
      e.preventDefault();
      e.stopPropagation();
      const id = Number(testBtn.dataset.id);
      const detailsEl = testBtn.closest("details.expandable-item");
      if (detailsEl) detailsEl.open = true;
      const urlInput = detailsEl ? detailsEl.querySelector('input[name="url"]') : null;
      const currentUrl = urlInput ? urlInput.value.trim() : null;
      const box = document.getElementById(`feed-preview-box-${id}`);
      box.classList.remove("hidden");
      box.innerHTML = `<p class="muted-label">⏳ Fetching live RSS feed preview...</p>`;
      try {
        const data = await apiFetch("/api/feeds/test", {
          method: "POST",
          body: JSON.stringify({ feed_id: id, url: currentUrl || undefined, max_entries: 10 }),
        });
        box.innerHTML = renderFeedPreviewHtml(data);
      } catch (err) {
        box.innerHTML = `<p style="color:var(--danger)">${escapeHtml(err.message)}</p>`;
      }
      return;
    }

    const delBtn = e.target.closest(".btn-delete-feed");
    if (delBtn) {
      e.preventDefault();
      const id = Number(delBtn.dataset.id);
      await apiFetch(`/api/feeds/${id}`, { method: "DELETE" });
      await loadFeeds();
      await loadSettings();
      showToast("Feed removed.", "info");
    }
  });

  feedsListEl.addEventListener("submit", async (e) => {
    const form = e.target.closest(".edit-feed-form");
    if (!form) return;
    e.preventDefault();
    const id = Number(form.dataset.id);
    const fd = new FormData(form);
    try {
      await apiFetch(`/api/feeds/${id}`, {
        method: "PUT",
        body: JSON.stringify({
          title: fd.get("title"),
          url: fd.get("url"),
          category: fd.get("category"),
          tags: parseTagsInput(fd.get("tags") || ""),
        }),
      });
      await loadFeeds();
      showToast("Feed updated!", "success");
    } catch (err) {
      showToast(err.message, "error");
    }
  });

  // --- Help Modals (? Buttons for Text Queries & Jev Queries) ---
  const textQueryHelpDialog = document.getElementById("text-query-help-dialog");
  const jevQueryHelpDialog = document.getElementById("jev-query-help-dialog");

  document.body.addEventListener("click", (e) => {
    if (e.target.closest(".open-text-query-help")) {
      e.preventDefault();
      if (textQueryHelpDialog && !textQueryHelpDialog.open) {
        textQueryHelpDialog.showModal();
      }
      return;
    }
    if (e.target.closest(".open-jev-query-help")) {
      e.preventDefault();
      if (jevQueryHelpDialog && !jevQueryHelpDialog.open) {
        jevQueryHelpDialog.showModal();
      }
    }
  });

  document.getElementById("btn-close-text-query-help")?.addEventListener("click", () => {
    textQueryHelpDialog?.close();
  });
  document.getElementById("btn-ok-text-query-help")?.addEventListener("click", () => {
    textQueryHelpDialog?.close();
  });
  document.getElementById("btn-close-jev-query-help")?.addEventListener("click", () => {
    jevQueryHelpDialog?.close();
  });
  document.getElementById("btn-ok-jev-query-help")?.addEventListener("click", () => {
    jevQueryHelpDialog?.close();
  });

  // --- Text-Based & Jev Queries Tab Controls ---
  const newTextQueryForm = document.getElementById("new-text-query-form");
  const newQueryForm = document.getElementById("new-query-form");
  const newQueryTypeSelect = document.getElementById("new-query-type");
  const newLevelsList = document.getElementById("new-query-levels-list");
  const DEFAULT_NEW_SCORE_LEVEL_PLACEHOLDERS = [
    "e.g. No mention or unrelated to the target methodology",
    "e.g. Briefly mentions or uses standard off-the-shelf methods",
    "e.g. Primary focus introducing or deeply applying the methodology",
  ];

  function setNewTextQueryError(message = "") {
    const banner = document.getElementById("new-text-query-error");
    const textEl = document.getElementById("new-text-query-error-text");
    if (!banner) return;
    if (message) {
      if (textEl) textEl.textContent = message;
      banner.classList.remove("hidden");
    } else {
      if (textEl) textEl.textContent = "";
      banner.classList.add("hidden");
    }
  }

  function syncNewTextQueryTargetUI() {
    const target = getSelectedRadioValue("new_text_query_target", "text_title_abstract");
    const isAuthor = target === "text_author";
    const nameInp = document.getElementById("new-text-query-name");
    const exprLabel = document.getElementById("new-text-query-expr-label");
    const exprInp = document.getElementById("new-text-query-expr");
    const hintEl = document.getElementById("new-text-query-hint");

    if (nameInp) {
      nameInp.placeholder = isAuthor
        ? "e.g. Favorite Lab / Author Watchlist"
        : "e.g. Spiking Plasticity Keywords";
    }
    if (exprLabel) {
      exprLabel.textContent = isAuthor
        ? "Author Search Expression"
        : "Title / Abstract Search Expression";
    }
    if (exprInp) {
      exprInp.placeholder = isAuthor
        ? "e.g. J Doe OR Sofia Muller OR Mario Rossi"
        : 'e.g. neur* AND (spik* OR "synaptic plasticity") AND NOT (fmri OR eeg)';
    }
    if (hintEl) {
      hintEl.innerHTML = isAuthor
        ? 'Accent- &amp; format-invariant (<code>Muller</code> = <code>Müller</code>, <code>J Doe</code>, <code>Jane Doe</code>, <code>Doe</code>). Supports <code>AND</code>, <code>OR</code>, <code>NOT</code>, <code>(...)</code>, and <code>;</code>.'
        : 'Case- &amp; accent-invariant (<code>Muller</code> = <code>Müller</code>). Supports word wildcards (<code>neur*</code>), exact <code>"phrases"</code>, <code>AND</code>, <code>OR</code>, <code>NOT</code>, and <code>(...)</code>.';
    }
    setNewTextQueryError("");
  }

  document.querySelectorAll('input[name="new_text_query_target"]').forEach((radio) => {
    radio.addEventListener("change", syncNewTextQueryTargetUI);
  });
  syncNewTextQueryTargetUI();

  document.getElementById("new-text-query-expr")?.addEventListener("input", () => {
    setNewTextQueryError("");
  });

  document.getElementById("btn-toggle-new-text-query")?.addEventListener("click", () => {
    if (!newTextQueryForm) return;
    const isNowVisible = newTextQueryForm.classList.toggle("hidden") === false;
    if (isNowVisible) {
      newQueryForm?.classList.add("hidden");
      setNewTextQueryError("");
      document.getElementById("new-text-query-name")?.focus();
    }
  });

  document.getElementById("btn-cancel-new-text-query")?.addEventListener("click", () => {
    setNewTextQueryError("");
    newTextQueryForm?.classList.add("hidden");
  });

  newTextQueryForm?.addEventListener("submit", async (e) => {
    e.preventDefault();
    const query_type = getSelectedRadioValue("new_text_query_target", "text_title_abstract");
    const name = (document.getElementById("new-text-query-name")?.value || "").trim();
    const weight = Number(document.getElementById("new-text-query-weight")?.value || 1.0);
    const instructions = (document.getElementById("new-text-query-expr")?.value || "").trim();
    setNewTextQueryError("");

    try {
      await apiFetch("/api/queries", {
        method: "POST",
        body: JSON.stringify({
          name,
          query_type,
          instructions,
          criteria: {},
          weight,
          enabled: true,
        }),
      });
      newTextQueryForm.reset();
      syncNewTextQueryTargetUI();
      newTextQueryForm.classList.add("hidden");
      state.dirtyTabs.archive = true;
      await Promise.all([loadQueries(), loadSettings()]);
      await loadActiveEntries();
      showToast("Created text query & scored all papers locally!", "success");
    } catch (err) {
      setNewTextQueryError(err.message || "Invalid text query expression.");
    }
  });

  function syncNewQueryTypeUI() {
    const isScore = newQueryTypeSelect.value === "score";
    document.getElementById("new-query-noul-criteria").classList.toggle("hidden", isScore);
    document.getElementById("new-query-score-criteria").classList.toggle("hidden", !isScore);
    newLevelsList.querySelectorAll(".score-level-input").forEach((inp) => {
      inp.required = isScore;
    });
  }

  function resetNewScoreLevels() {
    const isScore = newQueryTypeSelect.value === "score";
    newLevelsList.innerHTML = renderScoreLevelsInputs(DEFAULT_NEW_SCORE_LEVEL_PLACEHOLDERS, {
      asPlaceholders: true,
      required: isScore,
    });
  }

  resetNewScoreLevels();
  syncNewQueryTypeUI();

  document.getElementById("btn-toggle-new-query").addEventListener("click", () => {
    const isNowVisible = newQueryForm.classList.toggle("hidden") === false;
    if (isNowVisible) {
      newTextQueryForm?.classList.add("hidden");
    }
  });
  document.getElementById("btn-cancel-new-query").addEventListener("click", () => {
    newQueryForm.classList.add("hidden");
  });

  newQueryTypeSelect.addEventListener("change", syncNewQueryTypeUI);

  document.getElementById("btn-add-new-score-level").addEventListener("click", () => {
    const count = newLevelsList.querySelectorAll(".level-row").length;
    const isScore = newQueryTypeSelect.value === "score";
    const wrapper = document.createElement("div");
    wrapper.className = "level-row";
    wrapper.innerHTML = `
      <span class="level-index">Level ${count + 1}</span>
      <input type="text" class="input score-level-input" placeholder="Describe level ${count + 1}..." ${isScore ? "required" : ""} />
      <button type="button" class="btn btn-xs btn-ghost btn-remove-level">✕</button>
    `;
    newLevelsList.appendChild(wrapper);
  });

  newQueryForm.addEventListener("submit", async (e) => {
    e.preventDefault();
    const name = document.getElementById("new-query-name").value.trim();
    const query_type = newQueryTypeSelect.value;
    const weight = Number(document.getElementById("new-query-weight").value || 1.0);
    const instructions = document.getElementById("new-query-instructions").value.trim();

    let criteria = {};
    if (query_type === "score") {
      criteria = Array.from(newLevelsList.querySelectorAll(".score-level-input"))
        .map((inp) => inp.value.trim())
        .filter(Boolean);
      if (criteria.length < 2) {
        showToast("Please fill in at least 2 rubric levels.", "error");
        return;
      }
    } else {
      const t = document.getElementById("new-query-true-desc").value.trim();
      const f = document.getElementById("new-query-false-desc").value.trim();
      if (t || f) criteria = { true: t, false: f };
    }

    try {
      await apiFetch("/api/queries", {
        method: "POST",
        body: JSON.stringify({ name, query_type, instructions, criteria, weight, enabled: true }),
      });
      newQueryForm.reset();
      resetNewScoreLevels();
      syncNewQueryTypeUI();
      newQueryForm.classList.add("hidden");
      state.dirtyTabs.archive = true;
      await Promise.all([loadQueries(), loadSettings()]);
      await loadActiveEntries();
      const hasActiveEntries =
        Number(state.counts.active_entries || 0) > 0 || state.allActiveEntries.length > 0;
      showToast(
        hasActiveEntries
          ? `Created Decision query! Click '⚡ Score Unscored Active' on ${state.defaultRanking?.name || "Default Ranking"} to evaluate active papers.`
          : "Created Decision query!",
        "success"
      );
    } catch (err) {
      showToast(err.message, "error");
    }
  });

  // Delegated events for Expandable Queries List
  const queriesListEl = document.getElementById("queries-expandable-list");

  queriesListEl.addEventListener("change", async (e) => {
    if (e.target.classList.contains("query-enable-toggle")) {
      const id = Number(e.target.dataset.id);
      const enabled = e.target.checked;
      await apiFetch(`/api/queries/${id}`, {
        method: "PUT",
        body: JSON.stringify({ enabled }),
      });
      state.dirtyTabs.archive = true;
      await loadQueries();
      await loadActiveEntries();
      showToast(`Query ${enabled ? "enabled" : "disabled"} — rankings updated.`, "info");
      return;
    }

    if (e.target.classList.contains("query-quick-weight")) {
      const id = Number(e.target.dataset.id);
      const weight = Number(e.target.value || 0);
      await apiFetch(`/api/queries/${id}`, {
        method: "PUT",
        body: JSON.stringify({ weight }),
      });
      state.dirtyTabs.archive = true;
      await loadQueries();
      await loadActiveEntries();
      showToast(`Updated weight to ${weight} — rankings recalculated!`, "success");
      return;
    }

    if (e.target.classList.contains("edit-text-target-select")) {
      const form = e.target.closest(".edit-query-form");
      if (!form) return;
      const isAuthor = e.target.value === "text_author";
      const lbl = form.querySelector(".edit-text-expr-label");
      const hint = form.querySelector(".edit-text-expr-hint");
      if (lbl) {
        lbl.textContent = isAuthor
          ? "Author Search Expression"
          : "Title / Abstract Search Expression";
      }
      if (hint) {
        hint.innerHTML = isAuthor
          ? 'Matches individual authors across formats (<code>J Doe</code>, <code>Jane Doe</code>, <code>Doe</code>, <code>Müller</code> = <code>Muller</code>) with <code>AND</code> / <code>OR</code> / <code>NOT</code>.'
          : 'Case- &amp; accent-invariant. Supports word wildcards (<code>neur*</code>), exact <code>"phrases"</code>, <code>AND</code>, <code>OR</code>, <code>NOT</code>, and <code>(...)</code>.';
      }
      return;
    }

    if (e.target.classList.contains("edit-query-type-select")) {
      const form = e.target.closest(".edit-query-form");
      const isScore = e.target.value === "score";
      form.querySelector(".edit-noul-box").classList.toggle("hidden", isScore);
      form.querySelector(".edit-score-box").classList.toggle("hidden", !isScore);
      form.querySelectorAll(".edit-score-box .score-level-input").forEach((inp) => {
        inp.required = isScore;
      });
    }
  });

  queriesListEl.addEventListener("click", async (e) => {
    const selectTesterBtn = e.target.closest(".btn-select-query-in-tester");
    if (selectTesterBtn) {
      e.preventDefault();
      e.stopPropagation();
      const qid = selectTesterBtn.dataset.id;
      document.getElementById("tester-query-select").value = qid;
      showToast("Selected query in Individual Query Tester.", "info");
      return;
    }

    const addLevelBtn = e.target.closest(".btn-add-edit-level");
    if (addLevelBtn) {
      const container = addLevelBtn.closest(".edit-score-box").querySelector(".edit-levels-container");
      const count = container.querySelectorAll(".level-row").length;
      const row = document.createElement("div");
      row.className = "level-row";
      row.innerHTML = `
        <span class="level-index">Level ${count + 1}</span>
        <input type="text" class="input score-level-input" placeholder="Describe level ${count + 1}..." required />
        <button type="button" class="btn btn-xs btn-ghost btn-remove-level">✕</button>
      `;
      container.appendChild(row);
      return;
    }

    const delQueryBtn = e.target.closest(".btn-delete-query");
    if (delQueryBtn) {
      const id = Number(delQueryBtn.dataset.id);
      await apiFetch(`/api/queries/${id}`, { method: "DELETE" });
      state.dirtyTabs.archive = true;
      await Promise.all([loadQueries(), loadRankings(), loadSettings()]);
      await loadActiveEntries();
      showToast("Deleted query.", "info");
    }
  });

  document.body.addEventListener("click", (e) => {
    const removeLvlBtn = e.target.closest(".btn-remove-level");
    if (removeLvlBtn) {
      const list = removeLvlBtn.closest(".levels-list");
      if (list.querySelectorAll(".level-row").length <= 2) {
        showToast("A score query requires at least 2 rubric levels.", "error");
        return;
      }
      removeLvlBtn.closest(".level-row").remove();
      list.querySelectorAll(".level-row").forEach((r, i) => {
        r.querySelector(".level-index").textContent = `Level ${i + 1}`;
      });
    }
  });

  queriesListEl.addEventListener("submit", async (e) => {
    const form = e.target.closest(".edit-query-form");
    if (!form) return;
    e.preventDefault();
    const id = Number(form.dataset.id);
    const prevQuery = state.queries.find((q) => Number(q.id) === id) || null;
    const fd = new FormData(form);
    const nextName = String(fd.get("name") || "").trim();
    const query_type = fd.get("query_type");
    const nextInstructions = String(fd.get("instructions") || "").trim();
    const isText = isTextQueryType(query_type);
    let criteria = {};
    let jevCriteriaChanged = false;

    if (!isText && query_type === "score") {
      criteria = Array.from(form.querySelectorAll(".score-level-input"))
        .map((inp) => inp.value.trim())
        .filter(Boolean);
      if (criteria.length < 2) {
        showToast("Please fill in at least 2 rubric levels.", "error");
        return;
      }
      const prevLevels =
        prevQuery && Array.isArray(prevQuery.criteria)
          ? prevQuery.criteria.map((s) => String(s).trim())
          : [];
      jevCriteriaChanged =
        prevLevels.length !== criteria.length ||
        prevLevels.some((lvl, idx) => lvl !== criteria[idx]);
    } else if (!isText) {
      const t = (fd.get("true_desc") || "").trim();
      const f = (fd.get("false_desc") || "").trim();
      if (t || f) criteria = { true: t, false: f };
      const prevT = String((prevQuery && prevQuery.criteria && prevQuery.criteria.true) || "").trim();
      const prevF = String((prevQuery && prevQuery.criteria && prevQuery.criteria.false) || "").trim();
      jevCriteriaChanged = prevT !== t || prevF !== f;
    }

    const jevEvalSpecChanged =
      !isText &&
      Boolean(prevQuery) &&
      (prevQuery.query_type !== query_type ||
        String(prevQuery.instructions || "").trim() !== nextInstructions ||
        jevCriteriaChanged ||
        String(prevQuery.name || "").trim() !== nextName);

    try {
      await apiFetch(`/api/queries/${id}`, {
        method: "PUT",
        body: JSON.stringify({
          name: nextName,
          query_type,
          weight: Number(fd.get("weight") || 1.0),
          instructions: nextInstructions,
          criteria,
        }),
      });
      state.dirtyTabs.archive = true;
      await loadQueries();
      await loadActiveEntries();
      const hasActiveEntries =
        Number(state.counts.active_entries || 0) > 0 || state.allActiveEntries.length > 0;
      if (isText) {
        showToast("Saved text query & re-scored all papers locally!", "success");
      } else if (jevEvalSpecChanged && hasActiveEntries) {
        showToast(
          `Saved Decision query! Click '⚡ Score Unscored Active' on ${state.defaultRanking?.name || "Default Ranking"} to re-score active papers.`,
          "info"
        );
      } else {
        showToast("Saved Decision query & updated rankings!", "success");
      }
    } catch (err) {
      showToast(err.message, "error");
    }
  });

  // --- Single-Query Jev Tester Controls ---
  document.getElementById("btn-tester-load-feed").addEventListener("click", loadEntriesForTesterFeed);
  document.getElementById("tester-feed-select").addEventListener("change", loadEntriesForTesterFeed);
  document.getElementById("tester-entry-select").addEventListener("change", (e) => {
    selectTesterEntryByIndex(e.target.value);
  });
  document.getElementById("btn-run-jev-test").addEventListener("click", runSingleJevTest);

  // --- Settings Form & Provider Controls ---
  const settingProvSelect = document.getElementById("setting-ai-provider");
  if (settingProvSelect) {
    settingProvSelect.addEventListener("change", () => {
      updateSettingsProviderPreview(settingProvSelect.value, true);
    });
  }

  ["setting-provider-api-url", "setting-custom-provider-name", "setting-custom-portal-url"].forEach(
    (id) => {
      const inp = document.getElementById(id);
      if (inp) {
        inp.addEventListener("input", () => {
          const provId = document.getElementById("setting-ai-provider")?.value || "openrouter";
          updateSettingsProviderPreview(provId, false);
        });
      }
    }
  );

  const settingOpenPortalBtn = document.getElementById("btn-setting-open-portal");
  if (settingOpenPortalBtn) {
    settingOpenPortalBtn.addEventListener("click", () => {
      const provId = document.getElementById("setting-ai-provider")?.value || "openrouter";
      const customPortal = (document.getElementById("setting-custom-portal-url")?.value || "").trim();
      const spec = findProviderSpec(provId);
      const url = customPortal || spec.portal_url || "";
      openExternalUrl(url);
    });
  }

  const openCustomPortalBtn = document.getElementById("btn-open-custom-portal-url");
  if (openCustomPortalBtn) {
    openCustomPortalBtn.addEventListener("click", () => {
      const url = (document.getElementById("setting-custom-portal-url")?.value || "").trim();
      openExternalUrl(url);
    });
  }

  const manageKeyBtn = document.getElementById("btn-settings-manage-key");
  if (manageKeyBtn) {
    manageKeyBtn.addEventListener("click", () => {
      const provId = document.getElementById("setting-ai-provider")?.value || state.settings.ai_provider || "openrouter";
      syncSetupModalProvider(provId, false);
      openAuthModal(true);
    });
  }

  const fetchModelsBtn = document.getElementById("btn-fetch-provider-models");
  if (fetchModelsBtn) {
    fetchModelsBtn.addEventListener("click", async () => {
      const provider_id = document.getElementById("setting-ai-provider")?.value || "openrouter";
      const provider_api_url = (document.getElementById("setting-provider-api-url")?.value || "").trim();
      const origText = fetchModelsBtn.textContent;
      fetchModelsBtn.disabled = true;
      fetchModelsBtn.textContent = "⏳ Fetching...";
      try {
        const res = await apiFetch("/api/providers/models", {
          method: "POST",
          body: JSON.stringify({ provider_id, provider_api_url: provider_api_url || undefined }),
        });
        const models = res.models || [];
        populateModelDatalist(models);
        if (models.length > 0 && !document.getElementById("setting-jev-model").value.trim()) {
          document.getElementById("setting-jev-model").value = models[0];
        }
        showToast(
          `Loaded ${models.length} decision model(s) (${res.source === "live_endpoint" ? "live /models API" : "curated catalog"}).`,
          "success"
        );
      } catch (err) {
        showToast(err.message, "error");
      } finally {
        fetchModelsBtn.disabled = false;
        fetchModelsBtn.textContent = origText;
      }
    });
  }

  document.getElementById("settings-form").addEventListener("submit", async (e) => {
    e.preventDefault();
    const ai_provider = document.getElementById("setting-ai-provider")?.value || "openrouter";
    const provider_api_url = (document.getElementById("setting-provider-api-url")?.value || "").trim();
    const provider_wire_format = getSelectedRadioValue("provider_wire_format", "systemone");
    const jev_model = document.getElementById("setting-jev-model").value.trim();
    const custom_provider_name = (document.getElementById("setting-custom-provider-name")?.value || "").trim();
    const custom_portal_url = (document.getElementById("setting-custom-portal-url")?.value || "").trim();
    const max_entries_per_feed = Number(document.getElementById("setting-max-entries").value || 25);

    try {
      await apiFetch("/api/settings", {
        method: "PUT",
        body: JSON.stringify({
          ai_provider,
          provider_api_url,
          provider_wire_format,
          jev_model,
          custom_provider_name,
          custom_portal_url,
          max_entries_per_feed,
        }),
      });
      await Promise.all([loadSettings(), checkAuthStatus(false)]);
      showToast("Decision Provider, URL & Model saved!", "success");
    } catch (err) {
      showToast(err.message, "error");
    }
  });
}

async function initApp() {
  initEventListeners();
  await loadSettings();
  await Promise.all([
    loadWorkspaceInfo(),
    checkAuthStatus(true),
    loadFeeds(),
    loadQueries(),
    loadRankings(),
  ]);
  await loadActiveEntries();
}

document.addEventListener("DOMContentLoaded", initApp);
