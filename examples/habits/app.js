/* app.js – tracker de hábitos (DOMContentLoaded) */
document.addEventListener('DOMContentLoaded', () => {
  /* ----- elementos del DOM ----- */
  const form = document.getElementById('addHabit');
  const habitNameInp = document.getElementById('habitName');
  const habitList = document.querySelector('.habit-list');
  const todayText = document.getElementById('today-text');
  const ringText = document.getElementById('ring-text');
  const progressRing = document.querySelector('.progress-ring');

  /* ----- paleta de 6 colores (por posición) ----- */
  const palette = ['#00d4aa', '#00a8e1', '#ff6b6b', '#ffd93d',
                   '#7b2cbf', '#00b894'];

/* ----- mapping de iniciales de día (español) ----- */
const dayMap = {
  0: 'D',   // Domingo → D (mostramos D al final)
  1: 'L',   // Lunes
  2: 'M',   // Martes
  3: 'X',   // Miércoles → X
  4: 'J',   // Jueves
  5: 'V',   // Viernes
  6: 'S'    // Sábado
};
function dayInitial(dateStr) {
  const d = new Date(dateStr);
  const idx = d.getDay();          // 0=Dom,1=Lun,…,6=Sáb
  return dayMap[idx];              // devuelve la letra codificada
}

  /* ----- formatea la fecha de hoy (largo en español) ----- */
  function formatTodayDate() {
    const d = new Date();
    return d.toLocaleDateString('es-ES', {
      weekday: 'long', year: 'numeric',
      month: 'long', day: 'numeric'
    });
  }
  todayText.textContent = formatTodayDate(); // ej: "miércoles, 23 de diciembre"

  /* ----- API helpers ----- */
  async function api(method, url, body = null) {
    const opts = { method };
    if (body) {
      opts.headers = { 'Content-Type': 'application/json' };
      opts.body = JSON.stringify(body);
    }
    const fetchPromise = fetch(url, opts);
    const res = await fetchPromise;
    if (!res.ok) throw new Error('API error ' + res.status);
    return res.json();
  }

  /* ----- actualizar anillo global (hábits hechos hoy / total) ----- */
  function updateGlobalRing(done, total) {
    const pct = total ? done / total : 0;
    const circ = 2 * Math.PI * 36;            // r=36 del anillo
    progressRing.setAttribute('stroke-dasharray', circ);
    const offset = circ * (1 - pct);
    progressRing.style.strokeDashoffset = offset;
    ringText.textContent = `${done}/${total}`;
  }

  /* ----- renderizar una sola tarjeta de hábito ----- */
  function renderHabit(h, idx) {
    const color = palette[idx % palette.length]; // color por posición, sin repetir
    const isTodayMarked = h.last_marked === new Date().toISOString().split('T')[0];
    const streakDisplay = h.streak > 0 ? `${h.streak} 🔥` : '0';

    const li = document.createElement('li');
    li.className = 'habit-card';
    li.style.background = '#252930';
    li.style.setProperty('--habit-color', color); // usamos variable CSS

    // ---------- Botón redondo marcar/desmarcar ----------
    const markBtn = document.createElement('button');
    markBtn.className = 'mark-btn';
    markBtn.setAttribute('aria-pressed', isTodayMarked);
    markBtn.title = isTodayMarked ? 'Desmarcar hoy' : 'Marcar hoy';
    markBtn.style.borderColor = color; // color según posición
    markBtn.innerHTML = '<span></span>';
    if (isTodayMarked) markBtn.classList.add('active');

    markBtn.addEventListener('click', async () => {
      const currentlyActive = markBtn.classList.contains('active');
      // toggle visual
      markBtn.classList.toggle('active', !currentlyActive);
      // send appropriate API request: unmark when currently active, otherwise mark
      const url = currentlyActive
        ? `/api/habits/${h.id}/unmark`
        : `/api/habits/${h.id}`;
      await api('POST', url);
      loadAndRender(); // refrescar toda la lista
    });

    // ---------- Nombre del hábito ----------
    const nameSpan = document.createElement('span');
    nameSpan.className = 'habit-name';
    nameSpan.textContent = h.name;

    // ---------- Semana (letras L M X J V S D) ----------
    const weekContainer = document.createElement('div');
    weekContainer.className = 'week-letters';
    // h.week viene de hoy hacia atrás; invertimos para “viejo → hoy”
    const weekDays = [...h.week].reverse();
    for (let i = 0; i < 7; i++) {
      const dayData = weekDays[i] || { day: '', done: false };
      const letter = dayInitial(dayData.day);
      const sp = document.createElement('span');
      sp.className = `week-letter ${dayData.done ? 'done' : ''}`;
      sp.textContent = letter;
      weekContainer.appendChild(sp);
    }

    // ---------- Streak ----------
    const streakSpan = document.createElement('span');
    streakSpan.className = 'streak';
    streakSpan.textContent = streakDisplay;

    // ---------- Botón borrar (×) pequeño, gris, aparece al hover ----------
    const deleteBtn = document.createElement('button');
    deleteBtn.className = 'delete-btn';
    deleteBtn.title = 'Eliminar hábito';
    deleteBtn.innerHTML = '×';
    deleteBtn.addEventListener('click', async () => {
      if (confirm('¿Seguro que quieres eliminar este hábito?')) {
        await api('DELETE', `/api/habits/${h.id}`);
        loadAndRender();
      }
    });

    // Ensamblar la tarjeta
    li.append(
      markBtn,
      nameSpan,
      weekContainer,
      streakSpan,
      deleteBtn
    );
    return li;
  }

  /* ----- carga y renderizado completo ----- */
  async function loadAndRender() {
    // 1. Obtener datos de la API
    const data = await fetch('/api/habits').then(r => r.json());

    // 2. Calcular hoy y conteos para el anillo
    const todayIso = new Date().toISOString().split('T')[0];
    const todayCount = data.habits.filter(h => h.last_marked === todayIso).length;
    const total = data.habits.length;

    // 3. Actualizar anillo global
    updateGlobalRing(todayCount, total);

    // 4. Limpiar y renderizar lista
    habitList.innerHTML = '';

    if (!data.habits || data.habits.length === 0) {
      const empty = document.createElement('li');
      empty.className = 'habit-card empty-msg';
      empty.textContent = 'No hay hábitos todavía. Añade uno arriba.';
      habitList.appendChild(empty);
      return;
    }

    // 5. Renderizar cada hábito con su índice para el color
    data.habits.forEach((h, idx) => {
      const card = renderHabit(h, idx);
      habitList.appendChild(card);
    });
  }

  /* ----- formulario: añadir nuevo hábito ----- */
  form.addEventListener('submit', async e => {
    e.preventDefault();
    const name = habitNameInp.value.trim();
    if (!name) return;
    await api('POST', '/api/habits', { name });
    habitNameInp.value = '';
    loadAndRender();
  });

  // iniciar
  loadAndRender();
});