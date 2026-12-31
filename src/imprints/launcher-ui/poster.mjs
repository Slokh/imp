// Draws a share as a picture: the Imprint's art, name and result in its own colors and typeface.
// What this returns is what the player sees in the preview and what imp posts.
const WIDTH = 1200;
const PAD = 64;
const BYTES = 768 * 1024;
const SANS = "'Imp Inter', system-ui, sans-serif";
const VOICES = {
  block: [400, "'Imp Block'", 1], round: [800, "'Imp Round'", 1.12], book: [400, "'Imp Book'", 1.06], pixel: [600, "'Imp Pixel'", 1.12],
};

function wrap(pen, text, width) {
  const lines = [];
  let line = '';
  for (const word of text.split(/\s+/)) {
    const longer = line ? line + ' ' + word : word;
    if (line && pen.measureText(longer).width > width) {
      lines.push(line);
      line = word;
    } else line = longer;
  }
  return [...lines, line];
}

/// The largest size at which the words take at most this many lines, none too wide.
function fit(pen, text, width, most, [weight, family, scale]) {
  for (let size = 104; ; size -= 8) {
    const px = size * scale;
    pen.font = `${weight} ${px}px ${family}, ${SANS}`;
    const lines = wrap(pen, text, width);
    if (size <= 40 || (lines.length <= most && lines.every(line => pen.measureText(line).width <= width))) return { lines, px, font: pen.font };
  }
}

export async function drawPoster({ title, headline, look }, art) {
  const voice = VOICES[look.voice];
  await Promise.allSettled([document.fonts.load(`${voice[0]} 80px ${voice[1]}`), document.fonts.load(`700 40px ${SANS}`)]);
  const canvas = document.createElement('canvas');
  const pen = canvas.getContext('2d', { alpha: false });
  const shape = art ? art.width / art.height : 0;
  // Tall art, such as a phone's screen, goes beside the words; wide art goes above them.
  const beside = art && shape < 1.1;
  const picture = beside ? { width: Math.round(Math.min(600, Math.max(440, 840 * shape))), height: 840 }
    : { width: WIDTH, height: art ? Math.round(Math.min(720, WIDTH / shape)) : 0 };
  const room = (beside ? WIDTH - picture.width : WIDTH) - 2 * PAD;
  const words = fit(pen, headline ?? title, room, beside ? 5 : 3, voice);
  const line = words.px * 1.08;
  const name = headline ? 40 + 22 : 0;
  const tall = 2 * PAD + name + line * words.lines.length;
  canvas.width = WIDTH;
  canvas.height = Math.ceil(beside ? Math.max(picture.height, tall) : picture.height + tall);
  picture.height = beside ? canvas.height : picture.height;

  pen.fillStyle = look.paper;
  pen.fillRect(0, 0, canvas.width, canvas.height);
  if (art) {
    const scale = Math.max(picture.width / art.width, picture.height / art.height);
    const [width, height] = [picture.width / scale, picture.height / scale];
    pen.imageSmoothingQuality = 'high';
    pen.drawImage(art, (art.width - width) / 2, (art.height - height) / 2, width, height,
      beside ? WIDTH - picture.width : 0, 0, picture.width, picture.height);
  }
  pen.fillStyle = look.ink;
  pen.textBaseline = 'top';
  let y = canvas.height - tall + PAD;
  if (headline) {
    pen.font = `700 40px ${SANS}`;
    pen.fillText(title, PAD, y, room);
    y += name;
  }
  pen.font = words.font;
  for (const text of words.lines) {
    pen.fillText(text, PAD, y, room);
    y += line;
  }
  return canvas;
}

/// The poster as base64url JPEG, for the share request.
export async function encodePoster(canvas) {
  let blob;
  for (const quality of [.92, .75, .5]) {
    blob = await new Promise(resolve => canvas.toBlob(resolve, 'image/jpeg', quality));
    if (blob && blob.size <= BYTES) break;
  }
  if (!blob) throw new Error('Could not draw the card.');
  const url = await new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result);
    reader.onerror = () => reject(new Error('Could not draw the card.'));
    reader.readAsDataURL(blob);
  });
  return url.slice(url.indexOf(',') + 1).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '');
}
