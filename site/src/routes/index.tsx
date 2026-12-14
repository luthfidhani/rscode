import { createFileRoute } from "@tanstack/react-router";

import mark from "../../../port/assets/icon.png";
import { Desktop } from "../desktop";
import { Icon, RustMark } from "../icon";

export const Route = createFileRoute("/")({ component: Page });

const repo = "https://github.com/rokartur/rscode";
const latest = `${repo}/releases/latest`;
// Windows ships as a pre-release, which /releases/latest skips.
// Each icon has its own move while the pointer is on its button.
const platforms = [
  {
    os: "macos",
    name: "macOS",
    icon: "apple",
    href: latest,
    hover: "group-hover/download:motion-safe:animate-wiggle",
  },
  {
    os: "linux",
    name: "Linux",
    icon: "linux",
    href: latest,
    hover: "group-hover/download:motion-safe:animate-hop",
  },
  {
    os: "windows",
    name: "Windows",
    icon: "windows",
    href: `${repo}/releases`,
    hover: "group-hover/download:motion-safe:animate-pop",
  },
] as const;
const links = [
  ["Benchmark", `${repo}#benchmark`],
  ["Coverage", `${repo}#coverage`],
  ["Releases", `${repo}/releases`],
  ["Feedback", `${repo}/issues`],
  ["GitHub", repo],
] as const;

const rise = "motion-safe:animate-rise motion-reduce:animate-fade";

function Page() {
  return (
    <div className="mx-auto w-full max-w-[1148px] px-5 pb-20 text-base/tight [--indent:0px] sm:px-6 sm:pb-28 sm:[--indent:42px]">
      <header className={`ml-(--indent) w-fit pt-8 sm:pt-10 ${rise}`}>
        <img
          src={mark}
          alt=""
          width="256"
          height="256"
          className="-ml-1.5 size-16 max-w-none transition-transform duration-500 ease-out-expo hover:scale-105 hover:-rotate-6"
        />
      </header>

      <main>
        <section className="mt-7 ml-(--indent)">
          <h1
            className={`${rise} max-w-[460px] text-[22px]/[1.2] font-medium tracking-[-0.026em] [animation-delay:60ms]`}
          >
            Visual Studio Code, rebuilt in{" "}
            <span className="group/rust inline-flex items-baseline gap-[0.2em] whitespace-nowrap text-rust">
              <RustMark className="size-[0.95em] self-center transition-transform duration-700 ease-out-expo group-hover/rust:rotate-90 motion-reduce:transition-none" />
              Rust
            </span>
          </h1>
          <p
            className={`${rise} mt-2 max-w-[460px] text-lg/[1.4] tracking-[-0.014em] text-muted [animation-delay:120ms]`}
          >
            Your VS Code extensions, settings and shortcuts, in a native app that opens in{" "}
            <b className="font-medium text-fg">under a second</b> and uses{" "}
            <b className="font-medium text-fg">a sixth of the memory</b>.
          </p>
          <p className={`${rise} mt-8 flex flex-wrap gap-2.5 [animation-delay:180ms]`}>
            {platforms.map((platform) => (
              <DownloadAction key={platform.os} platform={platform} />
            ))}
          </p>
          <p
            className={`${rise} mt-4 text-xs/[1.35] tracking-[0.005em] text-subtle [animation-delay:240ms]`}
          >
            Free and open source, Apache-2.0. Extensions from Open VSX.
          </p>
        </section>

        <Desktop />

        <section className="mt-[38px] ml-(--indent) max-w-[620px] space-y-[19px] tracking-[-0.012em]">
          <p>
            RSCode is VS Code 1.150.0 as a native app in Rust on GPUI. The workbench, editor and
            services are Rust; extensions run unchanged in VS Code's own extension host, on Bun.
          </p>
          <p>
            Same look, keyboard, mouse, settings and extension API, checked part by part against the
            upstream source: 442 of 442 covered parts match VS Code 1:1. AI features, Microsoft
            services, telemetry and remote are left out on purpose.
          </p>
          <p>
            Not a fork: the repository holds the port only, and VS Code is a plain checkout of its
            release tag that the build reads and never edits.
          </p>
        </section>
      </main>

      <footer className="mt-[52px] ml-(--indent) text-[13px]/[1.35] tracking-[-0.01em] text-link">
        <nav className="flex flex-wrap gap-5">
          <span>RSCode</span>
          {links.map(([name, href]) => (
            <a key={name} href={href} className="transition-colors duration-150 hover:text-fg">
              {name}
            </a>
          ))}
        </nav>
        <p className="mt-3.5 text-xs">
          Not affiliated with Microsoft. Visual Studio Code is a trademark of Microsoft.
        </p>
      </footer>
    </div>
  );
}

function DownloadAction({ platform }: { platform: (typeof platforms)[number] }) {
  return (
    <a
      href={platform.href}
      data-os={platform.os}
      aria-label={`Download for ${platform.name}`}
      className="group/download flex h-10 items-center gap-2 rounded-xl px-4 text-[15px] font-medium whitespace-nowrap ring-1 ring-fg/15 transition-[background-color,box-shadow,opacity,scale] duration-150 ease-out ring-inset hover:bg-hover hover:ring-fg/25 active:scale-[0.97] detected:order-first detected:bg-primary detected:px-[18px] detected:text-on-primary detected:ring-0 detected:hover:bg-primary detected:hover:opacity-90"
    >
      <Icon
        name={platform.icon}
        className={`size-4 transition-transform duration-150 group-active/download:scale-85 in-detected:hidden ${platform.hover}`}
      />
      <Icon
        name="download"
        className="hidden size-4 transition-transform duration-150 group-active/download:scale-85 group-hover/download:motion-safe:animate-drop in-detected:inline-block"
      />
      <span>
        <span className="hidden in-detected:inline">Download for </span>
        {platform.name}
      </span>
    </a>
  );
}
