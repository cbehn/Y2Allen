(() => {
  "use strict";

  const THEME_STORAGE_KEY = "alexsim.studioTheme";
  const NOTES_PREFIX = "alexsim.skinNotes.";

  // State
  let simState = null;
  let currentSkinId = "";
  let currentData = null;
  let cacheBust = Date.now();
  let activeCategory = "all";
  let activeScope = null; // e.g. "screen:now_playing" or "part:titlebar"
  let searchQuery = "";
  let previewBackdrop = "checker";
  let thumbZoom = "auto";
  let pixelated = false;
  let loadedFontFaces = [];
  let toastTimer = null;

  // Modal state
  let modalItem = null; // { kind, ref, label, path, imgObj, colorObj }
  let dlgZoom = "fit";
  let dlgBackdrop = "checker";

  // DOM refs
  const elStatusPill = document.getElementById("assets-status-pill");
  const elSkinSelect = document.getElementById("skin-select");
  const elBtnActivate = document.getElementById("btn-activate-skin");
  const elBtnRefresh = document.getElementById("btn-refresh-assets");
  const elLinkManifest = document.getElementById("link-view-manifest");
  const elSkinTitle = document.getElementById("skin-title");
  const elBadgeActive = document.getElementById("badge-active");
  const elBadgeCoverShape = document.getElementById("badge-cover-shape");
  const elBadgeFormat = document.getElementById("badge-format");
  const elSkinAuthorDesc = document.getElementById("skin-author-desc");
  const elSkinDirRow = document.getElementById("skin-dir-row");
  const elSkinDirText = document.getElementById("skin-dir-text");
  const elBtnCopyDir = document.getElementById("btn-copy-dir");
  const elSummaryStrip = document.getElementById("summary-strip");
  const elSkinProblem = document.getElementById("skin-problem");
  const elSkinWarnings = document.getElementById("skin-warnings");
  const elSearch = document.getElementById("asset-search");
  const elTogglePixelated = document.getElementById("toggle-pixelated");
  const elChipUnused = document.getElementById("chip-unused");
  const elScopeBanner = document.getElementById("scope-banner");
  const elScopeLabel = document.getElementById("scope-label");
  const elBtnClearScope = document.getElementById("btn-clear-scope");

  const elSectionImages = document.getElementById("section-images");
  const elCountImages = document.getElementById("count-images");
  const elImagesGrid = document.getElementById("images-grid");
  const elImagesEmpty = document.getElementById("images-empty");

  const elSectionIcons = document.getElementById("section-icons");
  const elCountIcons = document.getElementById("count-icons");
  const elIconsGrid = document.getElementById("icons-grid");
  const elIconsEmpty = document.getElementById("icons-empty");

  const elSectionColors = document.getElementById("section-colors");
  const elCountColors = document.getElementById("count-colors");
  const elPaletteGroup = document.getElementById("palette-group");
  const elPaletteGrid = document.getElementById("palette-grid");
  const elCustomColorsGroup = document.getElementById("custom-colors-group");
  const elCustomColorsGrid = document.getElementById("custom-colors-grid");
  const elColorsEmpty = document.getElementById("colors-empty");

  const elSectionFonts = document.getElementById("section-fonts");
  const elCountFonts = document.getElementById("count-fonts");
  const elSpecimenInput = document.getElementById("specimen-input");
  const elFontsGrid = document.getElementById("fonts-grid");
  const elFontsEmpty = document.getElementById("fonts-empty");

  const elSectionLayouts = document.getElementById("section-layouts");
  const elCountLayouts = document.getElementById("count-layouts");
  const elScreensGroup = document.getElementById("screens-group");
  const elScreensGrid = document.getElementById("screens-grid");
  const elPartsGroup = document.getElementById("parts-group");
  const elPartsGrid = document.getElementById("parts-grid");
  const elLayoutsEmpty = document.getElementById("layouts-empty");

  const elSectionFiles = document.getElementById("section-files");
  const elCountFiles = document.getElementById("count-files");
  const elFilesTableWrap = document.getElementById("files-table-wrap");
  const elFilesTbody = document.getElementById("files-tbody");
  const elFilesEmpty = document.getElementById("files-empty");
  const elAtlasDetails = document.getElementById("atlas-details");
  const elAtlasDims = document.getElementById("atlas-dims");
  const elAtlasStage = document.getElementById("atlas-stage");
  const elAtlasCanvas = document.getElementById("atlas-canvas");

  const elNotesBar = document.getElementById("notes-bar");
  const elNotesBarCount = document.getElementById("notes-bar-count");
  const elNotesBarSkin = document.getElementById("notes-bar-skin");
  const elToast = document.getElementById("toast-pill");

  const elAssetDialog = document.getElementById("asset-dialog");
  const elDlgTitle = document.getElementById("dlg-title");
  const elDlgSubtitle = document.getElementById("dlg-subtitle");
  const elDlgStage = document.getElementById("dlg-stage");
  const elDlgImgFrame = document.getElementById("dlg-img-frame");
  const elDlgImg = document.getElementById("dlg-img");
  const elDlgSliceToggleWrap = document.getElementById("dlg-slice-toggle-wrap");
  const elDlgSliceGuides = document.getElementById("dlg-slice-guides");
  const elDlgSliceOverlay = document.getElementById("dlg-slice-overlay");
  const elDlgPixelated = document.getElementById("dlg-pixelated");
  const elDlgColorSwatch = document.getElementById("dlg-color-swatch");
  const elDlgCopyRef = document.getElementById("dlg-copy-ref");
  const elDlgOpenRaw = document.getElementById("dlg-open-raw");
  const elDlgMetaTable = document.getElementById("dlg-meta-table");
  const elDlgUsagesWrap = document.getElementById("dlg-usages-wrap");
  const elDlgUsagesList = document.getElementById("dlg-usages-list");
  const elDlgNoteInput = document.getElementById("dlg-note-input");
  const elDlgNoteSave = document.getElementById("dlg-note-save");
  const elDlgNoteDelete = document.getElementById("dlg-note-delete");

  const elNotesDialog = document.getElementById("notes-dialog");
  const elNotesDlgSub = document.getElementById("notes-dlg-sub");
  const elNotesList = document.getElementById("notes-list");
  const elNotesMdPreview = document.getElementById("notes-md-preview");

  // --- Utilities ---

  function showToast(msg) {
    elToast.textContent = msg;
    elToast.hidden = false;
    if (toastTimer) clearTimeout(toastTimer);
    toastTimer = setTimeout(() => {
      elToast.hidden = true;
    }, 2000);
  }

  async function copyText(text, label = "Copied") {
    try {
      await navigator.clipboard.writeText(text);
      showToast(label);
    } catch (_) {
      const ta = document.createElement("textarea");
      ta.value = text;
      ta.style.position = "fixed";
      ta.style.opacity = "0";
      document.body.appendChild(ta);
      ta.select();
      try {
        document.execCommand("copy");
        showToast(label);
      } catch (__) {
        showToast("Copy failed");
      }
      ta.remove();
    }
  }

  function formatBytes(n) {
    if (!n || n <= 0) return "0 B";
    if (n < 1024) return `${n} B`;
    if (n < 1024 * 1024) return `${(n / 1024).toFixed(n < 10 * 1024 ? 1 : 0)} KB`;
    return `${(n / (1024 * 1024)).toFixed(2)} MB`;
  }

  function fileUrl(skinId, relPath) {
    return `/api/skins/file?id=${encodeURIComponent(skinId)}&path=${encodeURIComponent(relPath)}&v=${cacheBust}`;
  }

  function backdropClass(mode) {
    if (mode === "skin") return "backdrop-skin";
    if (mode === "dark") return "backdrop-dark";
    if (mode === "light") return "backdrop-light";
    return "backdrop-checker";
  }

  function setBackdropClass(el, mode) {
    el.classList.remove("backdrop-checker", "backdrop-skin", "backdrop-dark", "backdrop-light");
    el.classList.add(backdropClass(mode));
  }

  function makePill(text, cls = "") {
    const span = document.createElement("span");
    span.className = cls ? `mini-pill ${cls}` : "mini-pill";
    span.textContent = text;
    return span;
  }

  function matchesSearch(...fields) {
    if (!searchQuery) return true;
    const hay = fields.filter(Boolean).join(" ").toLowerCase();
    return hay.includes(searchQuery);
  }

  // --- Theme Persistence ---

  function applyStudioTheme(mode) {
    if (mode === "auto" || !mode) {
      document.documentElement.removeAttribute("data-studio-theme");
      mode = "auto";
    } else {
      document.documentElement.setAttribute("data-studio-theme", mode);
    }
    document.querySelectorAll("[data-studio-theme]").forEach((b) => {
      b.setAttribute("aria-pressed", String(b.dataset.studioTheme === mode));
    });
  }

  try {
    applyStudioTheme(localStorage.getItem(THEME_STORAGE_KEY) || "auto");
  } catch (_) {
    applyStudioTheme("auto");
  }

  document.querySelectorAll("[data-studio-theme]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const mode = btn.dataset.studioTheme;
      applyStudioTheme(mode);
      try {
        localStorage.setItem(THEME_STORAGE_KEY, mode);
      } catch (_) {}
    });
  });

  // --- Light-dismiss fallback for <dialog closedby="any"> ---

  if (!("closedBy" in HTMLDialogElement.prototype)) {
    const outside = (e, dialog) => {
      const r = dialog.getBoundingClientRect();
      return e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom;
    };
    for (const dialog of document.querySelectorAll('dialog[closedby="any"]')) {
      let pressedOutside = false;
      dialog.addEventListener("pointerdown", (e) => {
        pressedOutside = outside(e, dialog);
      });
      dialog.addEventListener("pointerup", (e) => {
        if (pressedOutside && outside(e, dialog)) {
          dialog.close();
        }
      });
    }
  }

  // --- Per-Skin Change Notes ---

  function notesKey(skinId) {
    return `${NOTES_PREFIX}${skinId || "reborn-dark"}`;
  }

  function loadNotes(skinId) {
    try {
      const raw = localStorage.getItem(notesKey(skinId));
      return raw ? JSON.parse(raw) : {};
    } catch (_) {
      return {};
    }
  }

  function saveNotes(skinId, map) {
    try {
      if (Object.keys(map).length === 0) {
        localStorage.removeItem(notesKey(skinId));
      } else {
        localStorage.setItem(notesKey(skinId), JSON.stringify(map));
      }
    } catch (_) {}
    updateNotesBar();
  }

  function setNote(ref, text, meta = {}) {
    if (!currentData) return;
    const notes = loadNotes(currentData.id);
    const trimmed = text.trim();
    if (!trimmed) {
      delete notes[ref];
    } else {
      notes[ref] = {
        ref,
        text: trimmed,
        label: meta.label || ref,
        path: meta.path || "",
        updatedAt: Date.now(),
      };
    }
    saveNotes(currentData.id, notes);
  }

  function buildNotesMarkdown() {
    if (!currentData) return "";
    const notes = loadNotes(currentData.id);
    const entries = Object.values(notes).sort((a, b) => a.ref.localeCompare(b.ref));
    if (entries.length === 0) return "";
    const lines = [
      `## Skin Changes: ${currentData.name} (\`${currentData.id}\`)`,
    ];
    if (currentData.dir) {
      lines.push(`Folder: \`${currentData.dir}\``);
    }
    lines.push("");
    for (const n of entries) {
      const suffix = n.path && !n.ref.includes(n.path) ? ` (\`${n.path}\`)` : "";
      lines.push(`- **\`${n.ref}\`**${suffix}: ${n.text}`);
    }
    return lines.join("\n");
  }

  function updateNotesBar() {
    if (!currentData) {
      elNotesBar.hidden = true;
      return;
    }
    const notes = loadNotes(currentData.id);
    const count = Object.keys(notes).length;
    elNotesBar.hidden = count === 0;
    elNotesBarCount.textContent = `${count} change ${count === 1 ? "note" : "notes"}`;
    elNotesBarSkin.textContent = `${currentData.name} (${currentData.id})`;
  }

  // --- Data Loading ---

  async function fetchSimState() {
    const res = await fetch("/api/state");
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    simState = await res.json();
    populateSkinSelect();
    return simState;
  }

  function populateSkinSelect() {
    if (!simState) return;
    const prev = elSkinSelect.value;
    elSkinSelect.innerHTML = "";

    const folderGroup = document.createElement("optgroup");
    folderGroup.label = "Installed & Shipped Skins";
    for (const s of simState.skins) {
      const opt = document.createElement("option");
      opt.value = s.id;
      const tags = [];
      if (!simState.light_mode && simState.active_theme === s.id) tags.push("active");
      if (s.problem) tags.push("error");
      opt.textContent = tags.length ? `${s.name} (${tags.join(", ")})` : s.name;
      folderGroup.appendChild(opt);
    }
    if (simState.skins.length > 0) {
      elSkinSelect.appendChild(folderGroup);
    }

    const builtinGroup = document.createElement("optgroup");
    builtinGroup.label = "Built-in Firmware Themes";
    const darkOpt = document.createElement("option");
    darkOpt.value = "reborn-dark";
    darkOpt.textContent = !simState.light_mode && !simState.active_theme ? "Reborn Dark (active)" : "Reborn Dark";
    const lightOpt = document.createElement("option");
    lightOpt.value = "reborn-light";
    lightOpt.textContent = simState.light_mode ? "Reborn Light (active)" : "Reborn Light";
    builtinGroup.append(darkOpt, lightOpt);
    elSkinSelect.appendChild(builtinGroup);

    if (currentSkinId) {
      elSkinSelect.value = currentSkinId;
    } else if (prev) {
      elSkinSelect.value = prev;
    }
  }

  function pickInitialSkinId(state) {
    const params = new URLSearchParams(location.search);
    const fromUrl = params.get("skin");
    if (fromUrl) {
      if (fromUrl === "reborn-dark" || fromUrl === "reborn-light") return fromUrl;
      if (state.skins.some((s) => s.id === fromUrl)) return fromUrl;
    }
    if (!state.light_mode && state.active_theme) {
      return state.active_theme;
    }
    const vc = state.skins.find((s) => s.id === "vice-city-night" && !s.problem);
    if (vc) return vc.id;
    const firstValid = state.skins.find((s) => !s.problem);
    if (firstValid) return firstValid.id;
    return state.light_mode ? "reborn-light" : "reborn-dark";
  }

  async function loadSkinAssets(skinId, updateUrl = false) {
    currentSkinId = skinId;
    elStatusPill.textContent = "Loading…";
    elStatusPill.className = "pill pill-warn";
    if (elSkinSelect.value !== skinId) {
      elSkinSelect.value = skinId;
    }
    if (updateUrl) {
      const url = new URL(location.href);
      url.searchParams.set("skin", skinId);
      history.replaceState(null, "", url.toString());
    }

    try {
      const res = await fetch(`/api/skins/assets?id=${encodeURIComponent(skinId)}`);
      if (!res.ok) {
        const err = await res.json().catch(() => ({ error: `HTTP ${res.status}` }));
        throw new Error(err.error || `HTTP ${res.status}`);
      }
      currentData = await res.json();
      elStatusPill.textContent = `Loaded · ${currentData.name}`;
      elStatusPill.className = currentData.problem ? "pill pill-err" : "pill pill-ok";
      applySkinCssVars(currentData);
      await loadSkinFonts(currentData);
      renderAll();
      updateNotesBar();
    } catch (e) {
      elStatusPill.textContent = "Error";
      elStatusPill.className = "pill pill-err";
      elSkinProblem.hidden = false;
      elSkinProblem.textContent = `Failed to load skin assets: ${e.message}`;
    }
  }

  function applySkinCssVars(data) {
    const bg = data.palette.find((c) => c.key === "bg")?.resolved || "#171b2e";
    const text = data.palette.find((c) => c.key === "text")?.resolved || "#f5f6fc";
    document.documentElement.style.setProperty("--skin-bg", bg);
    document.documentElement.style.setProperty("--skin-text", text);
  }

  async function loadSkinFonts(data) {
    for (const face of loadedFontFaces) {
      try {
        document.fonts.delete(face);
      } catch (_) {}
    }
    loadedFontFaces = [];
    if (!data || data.is_builtin) return;

    const loads = data.fonts
      .filter((f) => f.exists && f.key)
      .map(async (f) => {
        const family = `SkinFont_${f.key.replace(/[^a-zA-Z0-9_]/g, "_")}_${cacheBust}`;
        f._family = family;
        try {
          const face = new FontFace(family, `url("${fileUrl(data.id, f.file)}")`);
          const loaded = await face.load();
          document.fonts.add(loaded);
          loadedFontFaces.push(loaded);
        } catch (_) {
          f._loadError = true;
        }
      });
    await Promise.allSettled(loads);
  }

  async function sendSimCommand(payload) {
    const res = await fetch("/api/command", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload),
    });
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    simState = await res.json();
    populateSkinSelect();
    return simState;
  }

  // --- Rendering ---

  function getScopeSet() {
    if (!activeScope || !currentData) return null;
    const isScreen = activeScope.startsWith("screen:");
    const name = activeScope.slice(activeScope.indexOf(":") + 1);
    const list = isScreen ? currentData.screens : currentData.parts;
    const entry = list.find((l) => l.name === name);
    if (!entry) return null;
    return {
      images: new Set(entry.images),
      fonts: new Set(entry.fonts),
      colors: new Set(entry.colors),
      parts: new Set(entry.parts_used),
      raw: activeScope,
    };
  }

  function renderAll() {
    if (!currentData) return;
    const d = currentData;
    const notes = loadNotes(d.id);
    const scope = getScopeSet();

    // Header metadata
    elSkinTitle.textContent = d.name;
    elBadgeActive.hidden = !d.is_active;
    elBtnActivate.disabled = d.is_active || Boolean(d.problem);
    elBtnActivate.textContent = d.is_active ? "Active in Simulator" : "Activate in Simulator";

    if (d.cover_shape) {
      elBadgeCoverShape.hidden = false;
      elBadgeCoverShape.textContent = `Covers: ${d.cover_shape}`;
    } else {
      elBadgeCoverShape.hidden = true;
    }
    if (d.format !== null && d.format !== undefined) {
      elBadgeFormat.hidden = false;
      elBadgeFormat.textContent = `Format v${d.format}`;
    } else {
      elBadgeFormat.hidden = true;
    }

    elSkinAuthorDesc.textContent = [d.author, d.version, d.description].filter(Boolean).join(" · ") || d.id;

    if (d.dir) {
      elSkinDirRow.hidden = false;
      elSkinDirText.textContent = d.dir;
      elLinkManifest.hidden = false;
      elLinkManifest.href = fileUrl(d.id, "skin.json");
    } else {
      elSkinDirRow.hidden = true;
      elLinkManifest.hidden = true;
    }

    elSkinProblem.hidden = !d.problem;
    if (d.problem) elSkinProblem.textContent = `Skin problem: ${d.problem}`;
    elSkinWarnings.hidden = !d.warnings || d.warnings.length === 0;
    if (d.warnings && d.warnings.length > 0) {
      elSkinWarnings.textContent = `Warnings (${d.warnings.length}): ${d.warnings.join(" | ")}`;
    }

    // Summary strip
    const s = d.summary;
    elSummaryStrip.innerHTML = "";
    const pushStat = (txt, cls = "") => {
      const p = document.createElement("span");
      p.className = cls ? `pill ${cls}` : "pill";
      p.textContent = txt;
      elSummaryStrip.appendChild(p);
    };
    pushStat(`${s.images} Images`);
    if (s.missing_images > 0) pushStat(`${s.missing_images} Missing`, "pill-err");
    if (s.unreferenced_images > 0) pushStat(`${s.unreferenced_images} Unused`, "pill-warn");
    if (s.icons > 0) pushStat(`${s.icons} Icons`);
    pushStat(`${s.palette_defined}/12 Palette + ${s.colors} Colors`);
    pushStat(`${s.fonts} Fonts`);
    if (s.missing_fonts > 0) pushStat(`${s.missing_fonts} Missing Fonts`, "pill-err");
    pushStat(`${s.screens} Screens · ${s.parts} Parts`);

    // Unused chip visibility
    const hasUnused =
      d.images.some((i) => i.unreferenced) || d.fonts.some((f) => f.unreferenced);
    elChipUnused.hidden = !hasUnused;
    if (!hasUnused && activeCategory === "unused") {
      activeCategory = "all";
      syncCategoryButtons();
    }

    // Scope banner
    if (scope) {
      elScopeBanner.hidden = false;
      elScopeLabel.textContent = `Filtered to ${activeScope}`;
    } else {
      elScopeBanner.hidden = true;
    }

    renderImages(d, notes, scope);
    renderIcons(d, scope);
    renderColors(d, notes, scope);
    renderFonts(d, notes, scope);
    renderLayouts(d, scope);
    renderFilesAndAtlas(d);
    syncSectionVisibility();
  }

  function syncCategoryButtons() {
    document.querySelectorAll("[data-category]").forEach((b) => {
      b.setAttribute("aria-pressed", String(b.dataset.category === activeCategory));
    });
  }

  function syncSectionVisibility() {
    const show = (cat) => activeCategory === "all" || activeCategory === cat;
    const isUnused = activeCategory === "unused";
    elSectionImages.hidden = !(show("images") || isUnused);
    elSectionIcons.hidden = !show("icons");
    elSectionColors.hidden = !show("colors");
    elSectionFonts.hidden = !(show("fonts") || isUnused);
    elSectionLayouts.hidden = !show("layouts");
    elSectionFiles.hidden = !show("files");
  }

  function renderImages(d, notes, scope) {
    elImagesGrid.innerHTML = "";
    const filtered = d.images.filter((img) => {
      if (activeCategory === "unused" && !img.unreferenced) return false;
      if (scope && (!img.key || !scope.images.has(img.key))) return false;
      const usageLocs = img.usages.map((u) => u.location).join(" ");
      return matchesSearch(img.key, img.path, img.format, img.special_role, img.icon_slots.join(" "), usageLocs);
    });
    elCountImages.textContent = String(filtered.length);
    elImagesEmpty.hidden = filtered.length > 0;

    for (const img of filtered) {
      const ref = img.key ? `images.${img.key}` : img.path;
      const note = notes[ref];

      const card = document.createElement("article");
      card.className = "asset-card";
      if (note) card.classList.add("has-note");
      if (!img.exists) card.classList.add("is-missing");
      if (img.unreferenced) card.classList.add("is-unused");

      const stage = document.createElement("div");
      stage.className = `img-stage ${backdropClass(previewBackdrop)}${pixelated ? " pixelated" : ""}`;
      if (thumbZoom !== "auto") {
        stage.classList.add("zoom-fixed");
      }
      stage.title = "Click to inspect full size";
      stage.addEventListener("click", () => openImageModal(img));

      if (img.exists) {
        const el = document.createElement("img");
        el.src = fileUrl(d.id, img.path);
        el.alt = img.key || img.path;
        el.loading = "lazy";
        if (thumbZoom !== "auto" && img.width && img.height) {
          const factor = Number(thumbZoom);
          el.style.width = `${img.width * factor}px`;
          el.style.height = `${img.height * factor}px`;
        }
        stage.appendChild(el);
      } else {
        const miss = document.createElement("span");
        miss.className = "missing-badge";
        miss.textContent = "MISSING FILE";
        stage.appendChild(miss);
      }

      const head = document.createElement("div");
      head.className = "card-head";
      const keyEl = document.createElement("span");
      keyEl.className = "card-key mono";
      keyEl.textContent = img.key || "(unlisted)";
      keyEl.title = img.key || img.path;
      const dimEl = document.createElement("span");
      dimEl.className = "muted-sm mono";
      dimEl.textContent = img.width && img.height ? `${img.width}×${img.height}` : img.format;
      head.append(keyEl, dimEl);

      const pathEl = document.createElement("div");
      pathEl.className = "card-path mono";
      pathEl.textContent = `${img.path} · ${formatBytes(img.size_bytes)}`;
      pathEl.title = img.path;

      const badges = document.createElement("div");
      badges.className = "badge-row";
      if (!img.exists) badges.appendChild(makePill("missing", "mini-pill-err"));
      if (img.unreferenced) badges.appendChild(makePill("unreferenced", "mini-pill-warn"));
      if (img.special_role) badges.appendChild(makePill(`role: ${img.special_role}`, "mini-pill-ok"));
      if (img.usages.some((u) => u.slice)) badges.appendChild(makePill("9-slice"));
      if (img.usages.some((u) => u.frames)) badges.appendChild(makePill("sprite"));
      for (const slot of img.icon_slots) {
        badges.appendChild(makePill(`icon: ${slot}`));
      }

      const usageLocations = [...new Set(img.usages.map((u) => u.location))];
      for (const loc of usageLocations.slice(0, 4)) {
        const chip = document.createElement("button");
        chip.type = "button";
        chip.className = "usage-chip";
        chip.textContent = loc.replace(/^(screen|part):/, "");
        chip.title = `Filter to ${loc}`;
        chip.addEventListener("click", () => setScope(loc));
        badges.appendChild(chip);
      }
      if (usageLocations.length > 4) {
        badges.appendChild(makePill(`+${usageLocations.length - 4} more`));
      }

      card.append(stage, head, pathEl, badges);

      if (note) {
        const np = document.createElement("div");
        np.className = "card-note-preview";
        np.textContent = note.text;
        card.appendChild(np);
      }

      const actions = document.createElement("div");
      actions.className = "card-actions";
      const btnInspect = document.createElement("button");
      btnInspect.type = "button";
      btnInspect.className = "btn-chip";
      btnInspect.textContent = "Inspect";
      btnInspect.addEventListener("click", () => openImageModal(img));

      const btnCopy = document.createElement("button");
      btnCopy.type = "button";
      btnCopy.className = "btn-chip";
      btnCopy.textContent = "Copy Ref";
      btnCopy.addEventListener("click", () => copyText(`${ref} (${img.path})`, `Copied ${ref}`));

      const btnNote = document.createElement("button");
      btnNote.type = "button";
      btnNote.className = "btn-chip";
      btnNote.textContent = note ? "Edit Note" : "+ Note";
      btnNote.addEventListener("click", () => openImageModal(img, true));

      actions.append(btnInspect, btnCopy, btnNote);
      card.appendChild(actions);
      elImagesGrid.appendChild(card);
    }
  }

  function renderIcons(d, scope) {
    elIconsGrid.innerHTML = "";
    const filtered = d.icons.filter((ic) => {
      if (scope && !scope.images.has(ic.image_key)) return false;
      return matchesSearch(ic.icon, ic.image_key, ic.image_path);
    });
    elCountIcons.textContent = String(filtered.length);
    elIconsEmpty.hidden = filtered.length > 0;
    if (d.icons.length === 0 && !searchQuery && !scope) {
      elIconsEmpty.textContent = "This skin uses the firmware's built-in icons.";
    } else {
      elIconsEmpty.textContent = "No icon overrides match the current filter.";
    }

    for (const ic of filtered) {
      const card = document.createElement("article");
      card.className = "icon-card";
      const stage = document.createElement("div");
      stage.className = `icon-stage ${backdropClass(previewBackdrop)}${pixelated ? " pixelated" : ""}`;
      const matchedImg = d.images.find((i) => i.key === ic.image_key);
      if (matchedImg) {
        stage.addEventListener("click", () => openImageModal(matchedImg));
      }
      if (ic.exists && ic.image_path) {
        const el = document.createElement("img");
        el.src = fileUrl(d.id, ic.image_path);
        el.alt = ic.icon;
        stage.appendChild(el);
      } else {
        const miss = document.createElement("span");
        miss.className = "mini-pill mini-pill-err";
        miss.textContent = "!";
        stage.appendChild(miss);
      }

      const info = document.createElement("div");
      info.className = "icon-info";
      const title = document.createElement("span");
      title.className = "card-key mono";
      title.textContent = ic.icon;
      const mapped = document.createElement("span");
      mapped.className = "card-path mono";
      mapped.textContent = `→ ${ic.image_key}${ic.image_path ? ` (${ic.image_path})` : ""}`;
      const actions = document.createElement("div");
      actions.className = "card-actions";
      const btnCopy = document.createElement("button");
      btnCopy.type = "button";
      btnCopy.className = "btn-chip";
      btnCopy.textContent = "Copy Ref";
      btnCopy.addEventListener("click", () => copyText(`icons.${ic.icon}`, `Copied icons.${ic.icon}`));
      actions.appendChild(btnCopy);
      info.append(title, mapped, actions);

      card.append(stage, info);
      elIconsGrid.appendChild(card);
    }
  }

  function renderColors(d, notes, scope) {
    elPaletteGrid.innerHTML = "";
    elCustomColorsGrid.innerHTML = "";

    const filterColor = (c) => {
      if (scope && !scope.colors.has(c.key)) return false;
      return matchesSearch(c.key, c.value, c.resolved, c.used_in.join(" "));
    };

    const pal = d.palette.filter(filterColor);
    const cus = d.colors.filter(filterColor);
    elCountColors.textContent = String(pal.length + cus.length);
    elPaletteGroup.hidden = pal.length === 0;
    elCustomColorsGroup.hidden = cus.length === 0;
    elColorsEmpty.hidden = pal.length + cus.length > 0;

    for (const c of pal) {
      elPaletteGrid.appendChild(buildColorCard(c, "palette", notes));
    }
    for (const c of cus) {
      elCustomColorsGrid.appendChild(buildColorCard(c, "colors", notes));
    }
  }

  function buildColorCard(c, group, notes) {
    const ref = `${group}.${c.key}`;
    const note = notes[ref];
    const card = document.createElement("article");
    card.className = "color-card";
    if (note) card.classList.add("has-note");

    const swBox = document.createElement("div");
    swBox.className = "color-swatch-box backdrop-checker";
    swBox.title = "Click to inspect or add note";
    swBox.addEventListener("click", () => openColorModal(c, group));
    const swFill = document.createElement("div");
    swFill.className = "color-swatch-fill";
    swFill.style.background = c.resolved;
    swBox.appendChild(swFill);

    const head = document.createElement("div");
    head.className = "card-head";
    const keyEl = document.createElement("span");
    keyEl.className = "card-key mono";
    keyEl.textContent = c.key;
    const hexEl = document.createElement("span");
    hexEl.className = "mono muted-sm";
    hexEl.textContent = c.resolved;
    head.append(keyEl, hexEl);

    const badges = document.createElement("div");
    badges.className = "badge-row";
    if (c.is_dynamic_accent) {
      badges.appendChild(makePill("cover-driven", "mini-pill-ok"));
    } else if (c.is_default) {
      badges.appendChild(makePill("default"));
    }
    if (c.contrast_on_bg !== null && c.contrast_on_bg !== undefined) {
      const cls = c.contrast_on_bg >= 4.5 ? "mini-pill-ok" : c.contrast_on_bg >= 3.0 ? "mini-pill-warn" : "mini-pill-err";
      badges.appendChild(makePill(`${c.contrast_on_bg.toFixed(2)}:1`, cls));
    }
    if (c.used_in.length > 0) {
      badges.appendChild(makePill(`${c.used_in.length} ${c.used_in.length === 1 ? "use" : "uses"}`));
    }

    card.append(swBox, head, badges);
    if (note) {
      const np = document.createElement("div");
      np.className = "card-note-preview";
      np.textContent = note.text;
      card.appendChild(np);
    }

    const actions = document.createElement("div");
    actions.className = "card-actions";
    const btnCopy = document.createElement("button");
    btnCopy.type = "button";
    btnCopy.className = "btn-chip";
    btnCopy.textContent = "Copy Ref";
    btnCopy.addEventListener("click", () => copyText(`${ref} (${c.resolved})`, `Copied ${ref}`));

    const btnNote = document.createElement("button");
    btnNote.type = "button";
    btnNote.className = "btn-chip";
    btnNote.textContent = note ? "Edit Note" : "+ Note";
    btnNote.addEventListener("click", () => openColorModal(c, group, true));

    actions.append(btnCopy, btnNote);
    card.appendChild(actions);
    return card;
  }

  function renderFonts(d, notes, scope) {
    elFontsGrid.innerHTML = "";
    const sampleText = elSpecimenInput.value || "Now Playing — 12:34 · 96 kHz FLAC";
    const filtered = d.fonts.filter((f) => {
      if (activeCategory === "unused" && !f.unreferenced) return false;
      if (scope && (!f.key || !scope.fonts.has(f.key))) return false;
      return matchesSearch(f.key, f.file, f.charset, f.used_in.join(" "));
    });
    elCountFonts.textContent = String(filtered.length);
    elFontsEmpty.hidden = filtered.length > 0;
    if (d.fonts.length === 0 && !searchQuery && !scope) {
      elFontsEmpty.textContent = "This skin uses the built-in Open Sans fonts.";
    } else {
      elFontsEmpty.textContent = "No fonts match the current filter.";
    }

    for (const f of filtered) {
      const ref = f.key ? `fonts.${f.key}` : f.file;
      const note = notes[ref];
      const card = document.createElement("article");
      card.className = "font-card";
      if (note) card.classList.add("has-note");

      const head = document.createElement("div");
      head.className = "card-head";
      const keyEl = document.createElement("span");
      keyEl.className = "card-key mono";
      keyEl.textContent = f.key || "(unlisted font)";
      const sizeEl = document.createElement("span");
      sizeEl.className = "mono muted-sm";
      sizeEl.textContent = f.size ? `${f.size}px` : formatBytes(f.size_bytes);
      head.append(keyEl, sizeEl);

      const pathEl = document.createElement("div");
      pathEl.className = "card-path mono";
      pathEl.textContent = `${f.file} · ${formatBytes(f.size_bytes)}`;

      const specimen = document.createElement("div");
      specimen.className = "font-specimen";
      specimen.textContent = f.exists ? sampleText : "Missing font file";
      if (f._family && !f._loadError) {
        specimen.style.fontFamily = `"${f._family}", sans-serif`;
      }
      if (f.size) {
        specimen.style.fontSize = `${Math.max(12, Math.min(34, f.size))}px`;
      }

      const badges = document.createElement("div");
      badges.className = "badge-row";
      if (!f.exists) badges.appendChild(makePill("missing", "mini-pill-err"));
      if (f.unreferenced) badges.appendChild(makePill("unreferenced", "mini-pill-warn"));
      if (f.charset) badges.appendChild(makePill(`charset: ${f.charset}`));
      for (const loc of f.used_in.slice(0, 4)) {
        const chip = document.createElement("button");
        chip.type = "button";
        chip.className = "usage-chip";
        chip.textContent = loc.replace(/^(screen|part):/, "");
        chip.addEventListener("click", () => setScope(loc));
        badges.appendChild(chip);
      }
      if (f.used_in.length > 4) {
        badges.appendChild(makePill(`+${f.used_in.length - 4} more`));
      }

      card.append(head, pathEl, specimen, badges);
      if (note) {
        const np = document.createElement("div");
        np.className = "card-note-preview";
        np.textContent = note.text;
        card.appendChild(np);
      }

      const actions = document.createElement("div");
      actions.className = "card-actions";
      const btnCopy = document.createElement("button");
      btnCopy.type = "button";
      btnCopy.className = "btn-chip";
      btnCopy.textContent = "Copy Ref";
      btnCopy.addEventListener("click", () => copyText(`${ref} (${f.file})`, `Copied ${ref}`));

      const btnNote = document.createElement("button");
      btnNote.type = "button";
      btnNote.className = "btn-chip";
      btnNote.textContent = note ? "Edit Note" : "+ Note";
      btnNote.addEventListener("click", () => openFontModal(f));

      actions.append(btnCopy, btnNote);
      card.appendChild(actions);
      elFontsGrid.appendChild(card);
    }
  }

  function renderLayouts(d, scope) {
    elScreensGrid.innerHTML = "";
    elPartsGrid.innerHTML = "";

    const filterLayout = (l, kind) => {
      if (scope && scope.raw !== `${kind}:${l.name}` && !(kind === "part" && scope.parts.has(l.name))) {
        return false;
      }
      return matchesSearch(l.name, l.images.join(" "), l.fonts.join(" "), l.colors.join(" "), l.parts_used.join(" "));
    };

    const screens = d.screens.filter((l) => filterLayout(l, "screen"));
    const parts = d.parts.filter((l) => filterLayout(l, "part"));
    elCountLayouts.textContent = String(screens.length + parts.length);
    elScreensGroup.hidden = screens.length === 0;
    elPartsGroup.hidden = parts.length === 0;
    elLayoutsEmpty.hidden = screens.length + parts.length > 0;

    for (const l of screens) {
      elScreensGrid.appendChild(buildLayoutCard(l, "screen"));
    }
    for (const l of parts) {
      elPartsGrid.appendChild(buildLayoutCard(l, "part"));
    }
  }

  function buildLayoutCard(l, kind) {
    const loc = `${kind}:${l.name}`;
    const card = document.createElement("div");
    card.className = "layout-card";
    card.setAttribute("role", "button");
    card.tabIndex = 0;
    card.setAttribute("aria-pressed", String(activeScope === loc));
    const toggle = () => setScope(activeScope === loc ? null : loc);
    card.addEventListener("click", (e) => {
      if (e.target.closest("button")) return;
      toggle();
    });
    card.addEventListener("keydown", (e) => {
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        toggle();
      }
    });

    const head = document.createElement("div");
    head.className = "layout-card-head";
    const nameEl = document.createElement("span");
    nameEl.className = "card-key mono";
    nameEl.textContent = l.name;
    const countEl = document.createElement("span");
    countEl.className = "muted-sm";
    countEl.textContent = `${l.element_count} el`;
    head.append(nameEl, countEl);

    const badges = document.createElement("div");
    badges.className = "badge-row";
    badges.appendChild(makePill(`${l.images.length} img`));
    badges.appendChild(makePill(`${l.fonts.length} fnt`));
    badges.appendChild(makePill(`${l.colors.length} col`));

    const footer = document.createElement("div");
    footer.className = "layout-card-footer";
    const btnFilter = document.createElement("button");
    btnFilter.type = "button";
    btnFilter.className = "btn-chip";
    btnFilter.textContent = activeScope === loc ? "Clear Filter" : "Filter";
    btnFilter.addEventListener("click", toggle);
    footer.appendChild(btnFilter);

    if (kind === "screen") {
      const btnJump = document.createElement("button");
      btnJump.type = "button";
      btnJump.className = "btn-chip";
      btnJump.textContent = "Jump in Sim";
      btnJump.addEventListener("click", async () => {
        try {
          if (currentData && !currentData.is_active && !currentData.problem) {
            const targetId = currentData.id === "reborn-dark" ? "" : currentData.id;
            await sendSimCommand({ cmd: "set_theme", id: targetId });
            currentData.is_active = true;
          }
          await sendSimCommand({ cmd: "set_screen", screen: l.name });
          showToast(`Jumped simulator to ${l.name}`);
        } catch (err) {
          showToast(`Jump failed: ${err.message}`);
        }
      });
      footer.appendChild(btnJump);
    }

    card.append(head, badges, footer);
    return card;
  }

  function renderFilesAndAtlas(d) {
    elFilesTbody.innerHTML = "";
    const files = d.other_files.filter((f) => matchesSearch(f.path));
    elCountFiles.textContent = String(files.length);
    elFilesTableWrap.hidden = files.length === 0;
    elFilesEmpty.hidden = files.length > 0;

    for (const f of files) {
      const tr = document.createElement("tr");
      const tdPath = document.createElement("td");
      tdPath.className = "mono";
      tdPath.textContent = f.path;
      const tdSize = document.createElement("td");
      tdSize.className = "mono";
      tdSize.textContent = formatBytes(f.size_bytes);
      const tdAct = document.createElement("td");
      const link = document.createElement("a");
      link.className = "btn-chip nav-action-link";
      link.href = fileUrl(d.id, f.path);
      link.target = "_blank";
      link.rel = "noopener";
      link.textContent = "Open";
      tdAct.appendChild(link);
      tr.append(tdPath, tdSize, tdAct);
      elFilesTbody.appendChild(tr);
    }

    if (d.is_active && d.atlas && d.atlas.width > 0 && d.atlas.height > 0) {
      elAtlasDetails.hidden = false;
      elAtlasDims.textContent = `${d.atlas.width}×${d.atlas.height}`;
    } else {
      elAtlasDetails.hidden = true;
      elAtlasDetails.open = false;
    }
  }

  elAtlasDetails.addEventListener("toggle", async () => {
    if (!elAtlasDetails.open || !currentData?.atlas) return;
    setBackdropClass(elAtlasStage, previewBackdrop);
    try {
      const res = await fetch("/api/skin/atlas.rgba");
      if (!res.ok) return;
      const w = Number(res.headers.get("X-Width") || 0);
      const h = Number(res.headers.get("X-Height") || 0);
      const buf = new Uint8Array(await res.arrayBuffer());
      if (w > 0 && h > 0 && buf.byteLength === w * h * 4) {
        elAtlasCanvas.width = w;
        elAtlasCanvas.height = h;
        const ctx = elAtlasCanvas.getContext("2d");
        ctx.putImageData(new ImageData(new Uint8ClampedArray(buf), w, h), 0, 0);
      }
    } catch (_) {}
  });

  function setScope(loc) {
    activeScope = loc;
    if (loc) {
      activeCategory = "all";
      syncCategoryButtons();
    }
    renderAll();
  }

  // --- Inspector Lightbox Modal ---

  function openImageModal(img, focusNote = false) {
    if (!currentData) return;
    const ref = img.key ? `images.${img.key}` : img.path;
    const notes = loadNotes(currentData.id);
    modalItem = {
      kind: "image",
      ref,
      label: img.key || img.path,
      path: img.path,
      imgObj: img,
    };

    elDlgTitle.textContent = img.key || img.path;
    elDlgSubtitle.textContent = `${ref} · ${img.path}`;
    elDlgColorSwatch.hidden = true;
    elDlgImgFrame.hidden = false;
    elDlgOpenRaw.hidden = !img.exists;
    elDlgOpenRaw.href = fileUrl(currentData.id, img.path);

    dlgBackdrop = previewBackdrop;
    dlgZoom = "fit";
    elDlgPixelated.checked = pixelated;
    syncModalControls();

    if (img.exists) {
      elDlgImg.src = fileUrl(currentData.id, img.path);
      elDlgImg.alt = img.key || img.path;
    } else {
      elDlgImg.removeAttribute("src");
      elDlgImg.alt = "Missing image";
    }

    const sliceUsage = img.usages.find((u) => u.slice);
    elDlgSliceToggleWrap.hidden = !sliceUsage;
    updateModalPreviewStyle();

    // Metadata
    const rows = [
      ["Key", img.key || "(unlisted on disk)"],
      ["Path", img.path],
      ["Dimensions", img.width && img.height ? `${img.width} × ${img.height} px` : "Unknown"],
      ["File size", formatBytes(img.size_bytes)],
      ["Format", img.format],
      ["Status", !img.exists ? "Missing" : img.unreferenced ? "Unreferenced" : "In use"],
    ];
    if (img.special_role) rows.push(["Special role", img.special_role]);
    if (img.icon_slots.length) rows.push(["Icon slots", img.icon_slots.join(", ")]);
    renderDlgMeta(rows);

    // Usages
    elDlgUsagesWrap.hidden = img.usages.length === 0;
    elDlgUsagesList.innerHTML = "";
    for (const u of img.usages) {
      const div = document.createElement("div");
      div.className = "dlg-usage-item mono";
      const parts = [u.location, u.kind];
      if (u.w || u.h) parts.push(`${u.w ?? "?"}×${u.h ?? "?"}`);
      if (u.slice) parts.push(`slice=[${u.slice.join(",")}]`);
      if (u.tint) parts.push(`tint=${u.tint}`);
      if (u.fill_mode) parts.push(`fill_mode=${u.fill_mode}`);
      if (u.frames) parts.push(`frames=${u.frames}${u.fps ? `@${u.fps}fps` : ""}`);
      div.textContent = parts.join(" · ");
      elDlgUsagesList.appendChild(div);
    }

    elDlgNoteInput.value = notes[ref]?.text || "";
    elDlgNoteDelete.hidden = !notes[ref];

    if (!elAssetDialog.open) elAssetDialog.showModal();
    if (focusNote) setTimeout(() => elDlgNoteInput.focus(), 0);
  }

  function openColorModal(c, group, focusNote = false) {
    if (!currentData) return;
    const ref = `${group}.${c.key}`;
    const notes = loadNotes(currentData.id);
    modalItem = {
      kind: "color",
      ref,
      label: c.key,
      path: "",
      colorObj: c,
    };

    elDlgTitle.textContent = c.key;
    elDlgSubtitle.textContent = `${ref} · ${c.resolved}`;
    elDlgImgFrame.hidden = true;
    elDlgSliceToggleWrap.hidden = true;
    elDlgColorSwatch.hidden = false;
    elDlgColorSwatch.style.background = c.resolved;
    elDlgOpenRaw.hidden = true;
    dlgBackdrop = "checker";
    syncModalControls();
    setBackdropClass(elDlgStage, "checker");

    const rows = [
      ["Token", ref],
      ["Manifest value", c.value || "(default)"],
      ["Resolved hex", c.resolved],
      ["Contrast on bg", c.contrast_on_bg !== null ? `${c.contrast_on_bg.toFixed(2)}:1` : "— (is bg)"],
      ["Origin", c.is_dynamic_accent ? "Cover-driven (default)" : c.is_default ? "Default" : "Skin manifest"],
    ];
    renderDlgMeta(rows);

    elDlgUsagesWrap.hidden = c.used_in.length === 0;
    elDlgUsagesList.innerHTML = "";
    for (const loc of c.used_in) {
      const div = document.createElement("div");
      div.className = "dlg-usage-item mono";
      div.textContent = loc;
      elDlgUsagesList.appendChild(div);
    }

    elDlgNoteInput.value = notes[ref]?.text || "";
    elDlgNoteDelete.hidden = !notes[ref];

    if (!elAssetDialog.open) elAssetDialog.showModal();
    if (focusNote) setTimeout(() => elDlgNoteInput.focus(), 0);
  }

  function openFontModal(f) {
    if (!currentData) return;
    const ref = f.key ? `fonts.${f.key}` : f.file;
    const notes = loadNotes(currentData.id);
    modalItem = {
      kind: "font",
      ref,
      label: f.key || f.file,
      path: f.file,
    };

    elDlgTitle.textContent = f.key || f.file;
    elDlgSubtitle.textContent = `${ref} · ${f.file}`;
    elDlgImgFrame.hidden = true;
    elDlgSliceToggleWrap.hidden = true;
    elDlgColorSwatch.hidden = true;
    elDlgOpenRaw.hidden = !f.exists;
    elDlgOpenRaw.href = fileUrl(currentData.id, f.file);

    renderDlgMeta([
      ["Slot", f.key || "(unlisted)"],
      ["File", f.file],
      ["Size", f.size ? `${f.size} px` : "—"],
      ["Charset", f.charset || "latin (default)"],
      ["File size", formatBytes(f.size_bytes)],
    ]);

    elDlgUsagesWrap.hidden = f.used_in.length === 0;
    elDlgUsagesList.innerHTML = "";
    for (const loc of f.used_in) {
      const div = document.createElement("div");
      div.className = "dlg-usage-item mono";
      div.textContent = loc;
      elDlgUsagesList.appendChild(div);
    }

    elDlgNoteInput.value = notes[ref]?.text || "";
    elDlgNoteDelete.hidden = !notes[ref];

    if (!elAssetDialog.open) elAssetDialog.showModal();
    setTimeout(() => elDlgNoteInput.focus(), 0);
  }

  function renderDlgMeta(rows) {
    elDlgMetaTable.innerHTML = "";
    for (const [k, v] of rows) {
      const dk = document.createElement("div");
      dk.className = "dlg-meta-key";
      dk.textContent = k;
      const dv = document.createElement("div");
      dv.className = "dlg-meta-val mono";
      dv.textContent = v;
      elDlgMetaTable.append(dk, dv);
    }
  }

  function syncModalControls() {
    document.querySelectorAll("[data-dlg-zoom]").forEach((b) => {
      b.setAttribute("aria-pressed", String(b.dataset.dlgZoom === dlgZoom));
    });
    document.querySelectorAll("[data-dlg-backdrop]").forEach((b) => {
      b.setAttribute("aria-pressed", String(b.dataset.dlgBackdrop === dlgBackdrop));
    });
  }

  function updateModalPreviewStyle() {
    setBackdropClass(elDlgStage, dlgBackdrop);
    elDlgImg.classList.toggle("pixelated", elDlgPixelated.checked);
    if (!modalItem || modalItem.kind !== "image" || !modalItem.imgObj) return;
    const img = modalItem.imgObj;

    let displayW = img.width || 0;
    let displayH = img.height || 0;
    if (dlgZoom === "fit") {
      elDlgImg.style.width = "";
      elDlgImg.style.height = "";
      elDlgImg.style.maxWidth = "100%";
      elDlgImg.style.maxHeight = "52dvh";
    } else {
      const factor = Number(dlgZoom);
      elDlgImg.style.maxWidth = "none";
      elDlgImg.style.maxHeight = "none";
      if (img.width && img.height) {
        displayW = img.width * factor;
        displayH = img.height * factor;
        elDlgImg.style.width = `${displayW}px`;
        elDlgImg.style.height = `${displayH}px`;
      }
    }

    const sliceUsage = img.usages.find((u) => u.slice);
    const showSlice = Boolean(sliceUsage && elDlgSliceGuides.checked && img.width && img.height);
    elDlgSliceOverlay.hidden = !showSlice;
    if (showSlice) {
      const [left, top, right, bottom] = sliceUsage.slice;
      document.getElementById("sl-left").style.left = `${(left / img.width) * 100}%`;
      document.getElementById("sl-right").style.right = `${(right / img.width) * 100}%`;
      document.getElementById("sl-top").style.top = `${(top / img.height) * 100}%`;
      document.getElementById("sl-bottom").style.bottom = `${(bottom / img.height) * 100}%`;
    }
  }

  // --- Notes Review Dialog ---

  function openNotesDialog() {
    if (!currentData) return;
    const notes = loadNotes(currentData.id);
    const entries = Object.values(notes).sort((a, b) => a.ref.localeCompare(b.ref));
    elNotesDlgSub.textContent = `${currentData.name} (${currentData.id}) · ${entries.length} note${entries.length === 1 ? "" : "s"}`;
    elNotesList.innerHTML = "";

    for (const n of entries) {
      const row = document.createElement("div");
      row.className = "note-row";
      const head = document.createElement("div");
      head.className = "row-between";
      const label = document.createElement("span");
      label.className = "card-key mono";
      label.textContent = n.path ? `${n.ref} (${n.path})` : n.ref;
      const btnDel = document.createElement("button");
      btnDel.type = "button";
      btnDel.className = "btn-chip";
      btnDel.textContent = "Remove";
      btnDel.addEventListener("click", () => {
        setNote(n.ref, "");
        renderAll();
        openNotesDialog();
      });
      head.append(label, btnDel);

      const ta = document.createElement("textarea");
      ta.rows = 2;
      ta.value = n.text;
      ta.addEventListener("input", () => {
        setNote(n.ref, ta.value, { label: n.label, path: n.path });
        elNotesMdPreview.textContent = buildNotesMarkdown();
        renderAll();
      });

      row.append(head, ta);
      elNotesList.appendChild(row);
    }

    elNotesMdPreview.textContent = buildNotesMarkdown() || "(No change notes yet)";
    if (!elNotesDialog.open) elNotesDialog.showModal();
  }

  // --- Event Wiring ---

  elSkinSelect.addEventListener("change", () => {
    activeScope = null;
    loadSkinAssets(elSkinSelect.value, true);
  });

  elBtnActivate.addEventListener("click", async () => {
    if (!currentData) return;
    try {
      const targetId = currentData.id === "reborn-dark" ? "" : currentData.id;
      await sendSimCommand({ cmd: "set_theme", id: targetId });
      showToast(`Activated ${currentData.name} in simulator`);
      await loadSkinAssets(currentData.id, false);
    } catch (err) {
      showToast(`Failed: ${err.message}`);
    }
  });

  elBtnRefresh.addEventListener("click", async () => {
    cacheBust = Date.now();
    await fetchSimState().catch(() => {});
    if (currentSkinId) {
      await loadSkinAssets(currentSkinId, false);
      showToast("Assets refreshed");
    }
  });

  elBtnCopyDir.addEventListener("click", () => {
    if (currentData?.dir) copyText(currentData.dir, "Copied folder path");
  });

  elSearch.addEventListener("input", () => {
    searchQuery = elSearch.value.trim().toLowerCase();
    renderAll();
  });

  document.querySelectorAll("[data-backdrop]").forEach((btn) => {
    btn.addEventListener("click", () => {
      previewBackdrop = btn.dataset.backdrop;
      document.querySelectorAll("[data-backdrop]").forEach((b) => {
        b.setAttribute("aria-pressed", String(b.dataset.backdrop === previewBackdrop));
      });
      renderAll();
    });
  });

  document.querySelectorAll("[data-zoom]").forEach((btn) => {
    btn.addEventListener("click", () => {
      thumbZoom = btn.dataset.zoom;
      document.querySelectorAll("[data-zoom]").forEach((b) => {
        b.setAttribute("aria-pressed", String(b.dataset.zoom === thumbZoom));
      });
      renderAll();
    });
  });

  elTogglePixelated.addEventListener("change", () => {
    pixelated = elTogglePixelated.checked;
    renderAll();
  });

  document.querySelectorAll("[data-category]").forEach((btn) => {
    btn.addEventListener("click", () => {
      activeCategory = btn.dataset.category;
      syncCategoryButtons();
      renderAll();
    });
  });

  elBtnClearScope.addEventListener("click", () => setScope(null));

  elSpecimenInput.addEventListener("input", () => {
    if (currentData) renderFonts(currentData, loadNotes(currentData.id), getScopeSet());
  });

  // Modal controls
  document.querySelectorAll("[data-dlg-zoom]").forEach((btn) => {
    btn.addEventListener("click", () => {
      dlgZoom = btn.dataset.dlgZoom;
      syncModalControls();
      updateModalPreviewStyle();
    });
  });

  document.querySelectorAll("[data-dlg-backdrop]").forEach((btn) => {
    btn.addEventListener("click", () => {
      dlgBackdrop = btn.dataset.dlgBackdrop;
      syncModalControls();
      updateModalPreviewStyle();
    });
  });

  elDlgPixelated.addEventListener("change", updateModalPreviewStyle);
  elDlgSliceGuides.addEventListener("change", updateModalPreviewStyle);

  elDlgCopyRef.addEventListener("click", () => {
    if (!modalItem) return;
    const text = modalItem.path ? `${modalItem.ref} (${modalItem.path})` : modalItem.ref;
    copyText(text, `Copied ${modalItem.ref}`);
  });

  elDlgNoteSave.addEventListener("click", () => {
    if (!modalItem) return;
    setNote(modalItem.ref, elDlgNoteInput.value, {
      label: modalItem.label,
      path: modalItem.path,
    });
    renderAll();
    showToast(elDlgNoteInput.value.trim() ? "Note saved" : "Note cleared");
    elAssetDialog.close();
  });

  elDlgNoteDelete.addEventListener("click", () => {
    if (!modalItem) return;
    setNote(modalItem.ref, "");
    renderAll();
    showToast("Note deleted");
    elAssetDialog.close();
  });

  // Notes bar & modal
  document.getElementById("btn-review-notes").addEventListener("click", openNotesDialog);
  document.getElementById("btn-copy-notes-md").addEventListener("click", () => {
    const md = buildNotesMarkdown();
    if (md) copyText(md, "Copied Markdown change list");
  });
  document.getElementById("btn-clear-notes-bar").addEventListener("click", () => {
    if (!currentData) return;
    saveNotes(currentData.id, {});
    renderAll();
    showToast("Cleared all notes for this skin");
  });
  document.getElementById("notes-dlg-copy").addEventListener("click", () => {
    const md = buildNotesMarkdown();
    if (md) copyText(md, "Copied Markdown change list");
  });
  document.getElementById("notes-dlg-clear").addEventListener("click", () => {
    if (!currentData) return;
    saveNotes(currentData.id, {});
    renderAll();
    elNotesDialog.close();
    showToast("Cleared all notes");
  });

  // Auto-refresh on window focus so edited PNGs/fonts update seamlessly
  window.addEventListener("focus", () => {
    if (!currentSkinId || elAssetDialog.open || elNotesDialog.open) return;
    cacheBust = Date.now();
    loadSkinAssets(currentSkinId, false);
  });

  // Boot
  (async () => {
    try {
      const state = await fetchSimState();
      const initialId = pickInitialSkinId(state);
      await loadSkinAssets(initialId, false);
    } catch (e) {
      elStatusPill.textContent = "Offline";
      elStatusPill.className = "pill pill-err";
      elSkinProblem.hidden = false;
      elSkinProblem.textContent = `Could not reach AlexSim API: ${e.message}`;
    }
  })();
})();
