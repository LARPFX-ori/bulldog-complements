(() => {
  "use strict";

  const state = {
    allEffects: [],
    filteredEffects: [],
    suite: "all",
    context: "all",
    query: "",
    showBeforeAll: false,
    modalIndex: -1,
  };

  const els = {
    totalCount: document.getElementById("total-count"),
    galleryRoot: document.getElementById("gallery-root"),
    suitePills: document.getElementById("suite-pills"),
    searchInput: document.getElementById("search-input"),
    visibleSummary: document.getElementById("visible-summary"),
    toggleBeforeAll: document.getElementById("toggle-before-all"),
    ctxButtons: Array.from(document.querySelectorAll(".ctx-btn")),
    lightbox: document.getElementById("lightbox"),
    modalTitle: document.getElementById("modal-title"),
    modalSuite: document.getElementById("modal-suite"),
    modalContext: document.getElementById("modal-context"),
    modalParams: document.getElementById("modal-params"),
    modalDesc: document.getElementById("modal-description"),
    modalId: document.getElementById("modal-id"),
    modalBundle: document.getElementById("modal-bundle"),
    modalImgAfter: document.getElementById("modal-img-after"),
    modalImgBefore: document.getElementById("modal-img-before"),
    compareClip: document.getElementById("compare-before-clip"),
    compareDivider: document.getElementById("compare-divider"),
    compareSlider: document.getElementById("compare-slider"),
    modalPrev: document.getElementById("modal-prev"),
    modalNext: document.getElementById("modal-next"),
    modalClose: document.getElementById("modal-close"),
    copyIdBtn: document.getElementById("copy-id-btn"),
  };

  function escapeHtml(text) {
    const div = document.createElement("div");
    div.textContent = text;
    return div.innerHTML;
  }

  function buildSuitePills(effects) {
    const counts = new Map();
    const names = new Map();
    for (const fx of effects) {
      counts.set(fx.suiteId, (counts.get(fx.suiteId) || 0) + 1);
      names.set(fx.suiteId, fx.suiteName);
    }

    const fragment = document.createDocumentFragment();
    const makePill = (id, label, count) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "suite-pill" + (state.suite === id ? " is-active" : "");
      btn.dataset.suite = id;
      btn.setAttribute("role", "tab");
      btn.setAttribute("aria-selected", String(state.suite === id));
      btn.innerHTML = `<span>${escapeHtml(label)}</span><span class="pill-count">${count}</span>`;
      btn.addEventListener("click", () => {
        state.suite = id;
        updateSuitePillStates();
        applyFiltersAndRender();
      });
      return btn;
    };

    fragment.appendChild(makePill("all", "Todas as suítes", effects.length));
    for (const [suiteId, count] of counts.entries()) {
      fragment.appendChild(makePill(suiteId, names.get(suiteId), count));
    }
    els.suitePills.replaceChildren(fragment);
  }

  function updateSuitePillStates() {
    for (const pill of els.suitePills.querySelectorAll(".suite-pill")) {
      const active = pill.dataset.suite === state.suite;
      pill.classList.toggle("is-active", active);
      pill.setAttribute("aria-selected", String(active));
    }
  }

  function matchesFilters(fx) {
    if (state.suite !== "all" && fx.suiteId !== state.suite) {
      return false;
    }
    if (state.context !== "all" && fx.context !== state.context) {
      return false;
    }
    if (state.query) {
      const haystack = `${fx.name} ${fx.id} ${fx.suiteName} ${fx.description} ${fx.context}`.toLowerCase();
      return haystack.includes(state.query);
    }
    return true;
  }

  function createCard(fx, flatIndex) {
    const article = document.createElement("article");
    article.className = "effect-card";
    article.tabIndex = 0;
    article.setAttribute("aria-label", `${fx.name} — ${fx.suiteName}`);

    const imgSrc = state.showBeforeAll ? fx.before : fx.preview;
    const shortId = fx.id.replace("br.com.bulldog.complements.", "");

    article.innerHTML = `
      <div class="thumb-wrap">
        <img
          class="thumb-img"
          src="${escapeHtml(imgSrc)}"
          data-after="${escapeHtml(fx.preview)}"
          data-before="${escapeHtml(fx.before)}"
          alt="Pré-visualização de ${escapeHtml(fx.name)}"
          loading="lazy"
          decoding="async"
          width="480"
          height="270"
        />
        <span class="thumb-badge ctx-${escapeHtml(fx.context)}">${escapeHtml(fx.context)}</span>
        <button class="peek-btn" type="button" title="Segure ou clique para ver o original">Antes</button>
      </div>
      <div class="card-body">
        <h3 class="card-title">${escapeHtml(fx.name)}</h3>
        <p class="card-desc">${escapeHtml(fx.description)}</p>
        <div class="card-meta">
          <span class="card-slug" title="${escapeHtml(fx.id)}">${escapeHtml(shortId)}</span>
          <span>${fx.paramCount} params</span>
        </div>
      </div>
    `;

    const img = article.querySelector(".thumb-img");
    const peekBtn = article.querySelector(".peek-btn");

    const setPeek = (showBefore) => {
      img.src = showBefore ? fx.before : fx.preview;
      peekBtn.classList.toggle("is-peeking", showBefore);
      peekBtn.textContent = showBefore ? "Original" : "Antes";
    };

    peekBtn.addEventListener("pointerenter", () => setPeek(true));
    peekBtn.addEventListener("pointerleave", () => setPeek(state.showBeforeAll));
    peekBtn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      const next = !peekBtn.classList.contains("is-peeking");
      setPeek(next);
    });

    article.addEventListener("click", () => openModal(flatIndex));
    article.addEventListener("keydown", (ev) => {
      if (ev.key === "Enter" || ev.key === " ") {
        ev.preventDefault();
        openModal(flatIndex);
      }
    });

    return article;
  }

  function applyFiltersAndRender() {
    state.filteredEffects = state.allEffects.filter(matchesFilters);
    const total = state.allEffects.length;
    const shown = state.filteredEffects.length;

    els.visibleSummary.textContent =
      shown === total
        ? `Exibindo todos os ${total} efeitos da versão 0.1.0`
        : `Exibindo ${shown} de ${total} efeitos`;

    if (shown === 0) {
      els.galleryRoot.innerHTML =
        '<div class="empty-state">Nenhum efeito corresponde aos filtros atuais.</div>';
      return;
    }

    // Group by suite preserving canonical catalog order.
    const groups = [];
    const bySuite = new Map();
    state.filteredEffects.forEach((fx, flatIndex) => {
      let group = bySuite.get(fx.suiteId);
      if (!group) {
        group = {
          suiteId: fx.suiteId,
          suiteName: fx.suiteName,
          bundle: fx.bundle,
          items: [],
        };
        bySuite.set(fx.suiteId, group);
        groups.push(group);
      }
      group.items.push({ fx, flatIndex });
    });

    const frag = document.createDocumentFragment();
    for (const group of groups) {
      const section = document.createElement("section");
      section.className = "suite-section";

      const heading = document.createElement("div");
      heading.className = "suite-heading";
      heading.innerHTML = `
        <div class="suite-heading-left">
          <h2>${escapeHtml(group.suiteName)}</h2>
          <span class="suite-bundle">${escapeHtml(group.bundle)}</span>
        </div>
        <span class="suite-count-label">${group.items.length} ${group.items.length === 1 ? "efeito" : "efeitos"}</span>
      `;

      const grid = document.createElement("div");
      grid.className = "cards-grid";
      for (const entry of group.items) {
        grid.appendChild(createCard(entry.fx, entry.flatIndex));
      }

      section.appendChild(heading);
      section.appendChild(grid);
      frag.appendChild(section);
    }

    els.galleryRoot.replaceChildren(frag);
  }

  function setCompareSplit(pct) {
    const clamped = Math.max(0, Math.min(100, Number(pct)));
    els.compareClip.style.clipPath = `inset(0 ${100 - clamped}% 0 0)`;
    els.compareDivider.style.left = `${clamped}%`;
    els.compareSlider.value = String(clamped);
  }

  function openModal(index) {
    if (index < 0 || index >= state.filteredEffects.length) return;
    state.modalIndex = index;
    const fx = state.filteredEffects[index];

    els.modalTitle.textContent = fx.name;
    els.modalSuite.textContent = fx.suiteName;
    els.modalContext.textContent = fx.context;
    els.modalParams.textContent = `${fx.paramCount} parâmetros`;
    els.modalDesc.textContent = fx.description;
    els.modalId.textContent = fx.id;
    els.modalBundle.textContent = fx.bundle;
    els.modalImgAfter.src = fx.preview;
    els.modalImgAfter.alt = `Resultado de ${fx.name}`;
    els.modalImgBefore.src = fx.before;
    els.modalImgBefore.alt = `Imagem original antes de ${fx.name}`;
    els.copyIdBtn.textContent = "Copiar ID OFX";

    setCompareSplit(35);
    els.lightbox.hidden = false;
    document.body.style.overflow = "hidden";
    els.modalClose.focus();
  }

  function closeModal() {
    if (els.lightbox.hidden) return;
    els.lightbox.hidden = true;
    document.body.style.overflow = "";
    state.modalIndex = -1;
  }

  function stepModal(delta) {
    if (state.modalIndex < 0 || state.filteredEffects.length === 0) return;
    const len = state.filteredEffects.length;
    openModal((state.modalIndex + delta + len) % len);
  }

  function bindEvents() {
    els.searchInput.addEventListener("input", (ev) => {
      state.query = ev.target.value.trim().toLowerCase();
      applyFiltersAndRender();
    });

    for (const btn of els.ctxButtons) {
      btn.addEventListener("click", () => {
        state.context = btn.dataset.context;
        for (const other of els.ctxButtons) {
          other.classList.toggle("is-active", other === btn);
        }
        applyFiltersAndRender();
      });
    }

    els.toggleBeforeAll.addEventListener("click", () => {
      state.showBeforeAll = !state.showBeforeAll;
      els.toggleBeforeAll.setAttribute("aria-pressed", String(state.showBeforeAll));
      els.toggleBeforeAll.textContent = state.showBeforeAll
        ? "Mostrar Efeitos (Depois)"
        : "Mostrar Original (Antes)";
      applyFiltersAndRender();
    });

    els.compareSlider.addEventListener("input", (ev) => setCompareSplit(ev.target.value));
    els.modalClose.addEventListener("click", closeModal);
    els.modalPrev.addEventListener("click", () => stepModal(-1));
    els.modalNext.addEventListener("click", () => stepModal(1));

    els.lightbox.addEventListener("click", (ev) => {
      if (ev.target && ev.target.dataset && ev.target.dataset.closeModal === "true") {
        closeModal();
      }
    });

    els.copyIdBtn.addEventListener("click", async () => {
      const id = els.modalId.textContent || "";
      try {
        await navigator.clipboard.writeText(id);
        els.copyIdBtn.textContent = "ID copiado!";
        setTimeout(() => {
          els.copyIdBtn.textContent = "Copiar ID OFX";
        }, 1600);
      } catch {
        els.copyIdBtn.textContent = id;
      }
    });

    document.addEventListener("keydown", (ev) => {
      if (!els.lightbox.hidden) {
        if (ev.key === "Escape") closeModal();
        if (ev.key === "ArrowLeft") stepModal(-1);
        if (ev.key === "ArrowRight") stepModal(1);
        return;
      }
      if (ev.key === "/" && document.activeElement !== els.searchInput) {
        ev.preventDefault();
        els.searchInput.focus();
      }
    });
  }

  async function init() {
    bindEvents();
    try {
      const resp = await fetch("data/effects-v0.1.0.json", { cache: "no-cache" });
      if (!resp.ok) {
        throw new Error(`HTTP ${resp.status}`);
      }
      const data = await resp.json();
      state.allEffects = Array.isArray(data.effects) ? data.effects : [];
      els.totalCount.textContent = String(state.allEffects.length);
      buildSuitePills(state.allEffects);
      applyFiltersAndRender();
    } catch (err) {
      els.galleryRoot.innerHTML = `<div class="empty-state">Erro ao carregar o catálogo v0.1.0 (${escapeHtml(
        String(err)
      )}). Se estiver abrindo localmente via <code>file://</code>, sirva a pasta <code>docs/</code> com um servidor HTTP local (ex.: <code>python -m http.server -d docs</code>).</div>`;
    }
  }

  init();
})();
