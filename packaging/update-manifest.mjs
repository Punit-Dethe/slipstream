// Makes the signed update.json of a release. Run it last, when all the files are final.
//   node packaging/update-manifest.mjs <version> <folder with the files> <notes.json> [private key]
// notes.json: [{ "title": "Short name", "text": "One plain sentence." }, …] with one to six entries.
//   node packaging/update-manifest.mjs key <new private key>     makes a key and prints its public half
import { createHash, createPrivateKey, createPublicKey, generateKeyPairSync, sign, verify } from "node:crypto";
import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

// The last 65 bytes of the public key: how the apps have it.
const point = (key) => createPublicKey(key).export({ type: "spki", format: "der" }).subarray(-65).toString("base64");
const [version, folder, notesFile, keyFile = join(homedir(), ".slipstream-release", "update-key.pem")] = process.argv.slice(2);

if (version === "key") {
    if (existsSync(folder)) throw new Error(`${folder} exists`);
    const { privateKey } = generateKeyPairSync("ec", { namedCurve: "P-256" });
    writeFileSync(folder, privateKey.export({ type: "pkcs8", format: "pem" }), { mode: 0o600, flag: "wx" });
    console.log(point(privateKey));
    process.exit();
}
if (!/^\d+\.\d+\.\d+$/.test(version ?? "")) throw new Error("Which version? Like 0.2.5");

const notes = JSON.parse(readFileSync(notesFile, "utf8"));
const fits = (text, most) => typeof text === "string" && text.trim() === text && text.length > 0 && text.length <= most;
if (!Array.isArray(notes) || notes.length < 1 || notes.length > 6 || !notes.every((n) => fits(n.title, 40) && fits(n.text, 140)))
    throw new Error("notes: one to six entries, a title of up to 40 and a text of up to 140 letters");

const KINDS = {
    "windows-x64": "windows-x64-setup.exe",
    "macos": "macos-universal.dmg",
    "linux-x64-deb": "linux-x86_64.deb",
    "linux-x64": "linux-x86_64.tar.gz",
    "android": "android.apk",
};
const there = readdirSync(folder);
const files = {};
for (const [kind, end] of Object.entries(KINDS)) {
    const name = `slipstream-${version}-${end}`;
    if (!there.includes(name)) { console.warn(`no ${name}: no update for ${kind}`); continue; }
    const bytes = readFileSync(join(folder, name));
    files[kind] = { name, size: bytes.length, sha256: createHash("sha256").update(bytes).digest("hex") };
}
if (!Object.keys(files).length) throw new Error(`nothing of ${version} in ${folder}`);

const key = createPrivateKey(readFileSync(keyFile));
const manifest = Buffer.from(JSON.stringify({ format: 1, version, date: new Date().toISOString().slice(0, 10), notes, files }, null, 1) + "\n");
const signature = sign("sha256", manifest, key);
if (!verify("sha256", manifest, createPublicKey(key), signature)) throw new Error("the signature does not fit");
writeFileSync(join(folder, "update.json"), manifest);
writeFileSync(join(folder, "update.json.sig"), signature.toString("base64") + "\n");
console.log(`update.json of ${version}: ${Object.keys(files).join(", ")}\nsigned with ${point(key)}`);
