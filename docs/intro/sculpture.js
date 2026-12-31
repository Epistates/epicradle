// Project an elliptical tube made of fine glass ribs. Build the rib geometry
// once, then rotate, sort back-to-front and light it for each requested time.
window.epicradleSculpture = function (canvas, timeline, duration, camera) {
  // Keep the fine ribs at native resolution for the 4K export.
  const density = Math.min(2, Math.max(1, window.devicePixelRatio));
  canvas.style.width = "1920px";
  canvas.style.height = "1080px";
  canvas.width = 1920 * density;
  canvas.height = 1080 * density;
  const ctx = canvas.getContext("2d");
  ctx.scale(density, density);
  const { sin, cos, PI, pow, max } = Math;
  const tau = 2 * PI;
  const ribs = Array.from({length: 320}, (_, i) => {
    const a = i * tau / 320;
    const x = 302 * cos(a), y = 394 * sin(a);
    const normal = Math.atan2(302 * sin(a), 394 * cos(a));
    const radius = 110 + 8 * sin(3 * a);
    const section = Array.from({length: 48}, (_, j) => {
      const b = j * tau / 48;
      return [x + radius * cos(b) * cos(normal), y + radius * cos(b) * sin(normal), radius * sin(b)];
    });
    return {x, y, a, section};
  });

  function draw(t) {
    const {x, y, scale, yaw, pitch, roll, light, alpha = 1} = camera(t);
    ctx.clearRect(0, 0, 1920, 1080);
    ctx.save();
    ctx.translate(x, y);
    ctx.rotate(roll);
    ctx.scale(scale, scale);
    ctx.globalAlpha = alpha;
    const halo = ctx.createRadialGradient(0, 0, 100, 0, 0, 750);
    halo.addColorStop(0, "rgba(29,214,184,.055)");
    halo.addColorStop(.43, "rgba(33,218,182,.19)");
    halo.addColorStop(1, "rgba(10,142,129,0)");
    ctx.fillStyle = halo;
    ctx.fillRect(-750, -750, 1500, 1500);

    // Fixed distribution of dust in the light cone, without frame-to-frame noise.
    for (let i = 1; i <= 630; i++) {
      const a = i * 2.39996 + .035 * t;
      const d = 348 + (i * 193 % 790);
      const size = .55 + 1.35 * pow(cos(i), 8);
      ctx.fillStyle = 'rgba(162,255,234,' + (.31 + .27 * cos(t * 2 + i)) + ')';
      ctx.fillRect(d * cos(a), d * sin(a) * 1.15, size, size);
    }
    const cy = cos(yaw), sy = sin(yaw), cp = cos(pitch), sp = sin(pitch);
    const order = ribs.map(rib => ({rib, z: rib.y * sp - rib.x * sy * cp})).sort((a, b) => a.z - b.z);
    for (const {rib, z} of order) {
      const edge = (z + 400) / 800;
      const phase = rib.a + light;
      const shine = max(0, sin(phase * 2 - .5)) ** 9;
      const glint = max(0, cos(phase * 3 + .8)) ** 22;
      const power = .25 + .5 * edge + .3 * shine + .25 * glint;
      const line = new Path2D();
      let x0, y0, x1, y1;
      for (let j = 0; j < rib.section.length; j++) {
        const [u, v, w] = rib.section[j];
        const h = w * cy - u * sy;
        const perspective = 1850 / (1850 - v * sp - h * cp);
        const px = (u * cy + w * sy) * perspective;
        const py = (v * cp - h * sp) * perspective;
        if (j === 0) { x0 = px; y0 = py; }
        if (j === 24) { x1 = px; y1 = py; }
        line.lineTo(px, py);
      }
      line.closePath();
      const color = ctx.createLinearGradient(x0,y0,x1,y1);
      color.addColorStop(0, 'rgba(142,255,235,' + power + ')');
      color.addColorStop(.15, 'rgba(30,192,151,' + .57 * power + ')');
      color.addColorStop(.36 + .14 * sin(phase), 'rgba(212,255,245,' + (.22 + shine * .77) + ')');
      color.addColorStop(.57, 'rgba(36,156,168,.25)');
      color.addColorStop(.81, 'rgba(108,255,203,' + power + ')');
      color.addColorStop(1, 'rgba(219,255,247,' + (.36 + glint * .62) + ')');
      ctx.fillStyle = 'rgba(4,29,33,.22)';
      ctx.fill(line);
      ctx.lineWidth = 1.6 + .86 * shine + .55 * glint;
      ctx.strokeStyle = color;
      ctx.stroke(line);
    }
    ctx.restore();
  }

  // A setter is seekable even when a frame export suppresses tween callbacks.
  const playhead = {
    get seconds() { return 0; },
    set seconds(value) { draw(value); }
  };
  draw(0);
  timeline.fromTo(playhead, {seconds: 0}, {seconds: duration, duration, ease: "none"}, 0);
};

// Use the same frame and fixed cell width for a glyph and its trailing cursor.
window.epicradleType = function (timeline, element, start, interval) {
  const cursor = element.nextElementSibling;
  const letters = [...element.textContent].map(char => {
    const letter = document.createElement("span");
    letter.textContent = char;
    letter.className = "glyph";
    return letter;
  });
  element.replaceChildren(...letters);
  timeline.fromTo(letters, {opacity: 0}, {opacity: 1, duration: .02, stagger: interval}, start);
  letters.forEach((_, index) => {
    timeline.set(cursor, {left: (.06 + (index + 1) * .6) + "em"}, start + index * interval);
  });
};
