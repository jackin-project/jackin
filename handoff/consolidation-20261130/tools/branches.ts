import { readFile, writeFile } from "node:fs/promises";

const dir = ".git/consolidation";
const snapshot = Bun.argv[2] ?? `${dir}/refs.tsv`;
const output = Bun.argv[3] ?? `${dir}/branches.json`;
const reconciliation = "rewrite/reconciliation/branch-porting-2026-11-25";
const git = async (...args: string[]) => {
  const child = Bun.spawn(["git", ...args], { stdout: "pipe", stderr: "pipe" });
  const [stdout, stderr, status] = await Promise.all([
    new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited,
  ]);
  return { stdout: stdout.trimEnd(), stderr, status };
};
const required = async (...args: string[]) => {
  const result = await git(...args);
  if (result.status !== 0) throw new Error(`git ${args.join(" ")}: ${result.stderr}`);
  return result.stdout;
};
const refs = (await readFile(snapshot, "utf8")).trimEnd().split("\n")
  .map((line): [string, string] => {
    const [sha, ref] = line.split("\t");
    if (!sha || !ref) throw new Error(`Invalid ref line ${line}`);
    return [sha, ref];
  }).filter(([, ref]) => ref.startsWith("refs/heads/"));
const main = refs.find(([, ref]) => ref === "refs/heads/main")?.[0];
if (!main) throw new Error("Missing main in snapshot");
const old = new Map<string, { sha: string; verdict: string }>();
for (const line of (await readFile(`${reconciliation}/manifest-2026-11-24-snapshot.tsv`, "utf8")).split("\n")) {
  const [kind, branch, sha, , , , , , verdict] = line.split("\t");
  if (kind === "remote" && branch && sha && verdict) old.set(branch, { sha, verdict });
}
const retirement = await readFile(`${reconciliation}/deletion-manifest.md`, "utf8");
const prior = new Map(Array.from(retirement.matchAll(/^\| `([^`]+)` \| ([a-f0-9]{12}) \| [^|]+ \| ([A-Z-]+) \|/gm),
  ([, branch, sha, verdict]) => [branch!, { sha: sha!, verdict: verdict! }]));
const identical = new Map<string, string[]>();
for (const [sha, ref] of refs) identical.set(sha, [...(identical.get(sha) ?? []), ref.slice(11)]);

async function compare(sha: string) {
  const [base, counts, tree] = await Promise.all([
    git("merge-base", "--all", main!, sha),
    required("rev-list", "--left-right", "--count", `${main}...${sha}`),
    required("rev-parse", `${sha}^{tree}`),
  ]);
  if (base.status > 1) throw new Error(base.stderr);
  const bases = base.stdout.split("\n").filter(Boolean);
  const [behind, ahead] = counts.split("\t").map(Number);
  const [paths, mainDifferences, cherryCounts] = await Promise.all([
    bases.length === 1 ? required("diff", "--no-renames", "--name-only", "-z", bases[0]!, sha) : "",
    bases.length === 1 ? required("diff", "--no-renames", "--name-only", "-z", main!, sha) : "",
    ahead && bases.length ? required("rev-list", "--right-only", "--cherry-pick", "--count", `${main}...${sha}`) : "",
  ]);
  const changedPaths = paths.split("\0").filter(Boolean);
  const mainDiff = new Set(mainDifferences.split("\0").filter(Boolean));
  return { bases, behind, ahead, tree, paths: changedPaths,
    changedPathsDifferingFromMain: changedPaths.filter(path => mainDiff.has(path)),
    nonEquivalentCommits: cherryCounts === "" ? null : Number(cherryCounts) };
}

const data = new Map<string, Awaited<ReturnType<typeof compare>>>();
const queue = [...identical.keys()];
await Promise.all(Array.from({ length: 8 }, async () => {
  for (let sha = queue.shift(); sha !== undefined; sha = queue.shift()) data.set(sha, await compare(sha));
}));
const rows = refs.map(([sha, ref]) => {
  const branch = ref.slice(11);
  const comparison = data.get(sha)!;
  const before = old.get(branch);
  const checked = prior.get(branch);
  const active = branch === "main";
  return { branch, sha, main, ...comparison, identicalTips: identical.get(sha),
    baseline: before ?? null, retirementAudit: checked ?? null,
    baselineMatch: before?.sha === sha,
    retirementAuditMatch: checked !== undefined && sha.startsWith(checked.sha),
    classification: active ? "PRESERVE" : comparison.ahead === 0 ? "CONTAINED" : null,
    evidence: active ? "default branch" : comparison.ahead === 0 ? "tip reachable from main" : "semantic disposition pending",
  };
});
await writeFile(output, JSON.stringify(rows, null, 2) + "\n");
console.log({ branches: rows.length, uniqueTips: data.size, priorSnapshotMatches: rows.filter(r => r.baselineMatch).length,
  retirementMatches: rows.filter(r => r.retirementAuditMatch).length, containedByAncestry: rows.filter(r => r.classification === "CONTAINED").length,
  noCommonAncestor: rows.filter(r => !r.bases.length).length });
