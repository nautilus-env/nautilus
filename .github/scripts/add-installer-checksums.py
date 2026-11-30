import argparse
import re
from pathlib import Path


def add_checksums(installer: Path) -> None:
    script = installer.read_text(encoding="utf-8")
    archives = sorted(set(re.findall(r'"artifact_name" = "([^"]+)"', script)))
    if not archives:
        raise ValueError(f"{installer}: no archive names in the generated installer")

    checksums = []
    for archive in archives:
        checksum_file = installer.with_name(f"{archive}.sha256")
        match = re.fullmatch(
            rf"([0-9a-fA-F]{{64}}) [ *]{re.escape(archive)}\s*",
            checksum_file.read_text(encoding="utf-8"),
        )
        if not match:
            raise ValueError(f"{checksum_file}: invalid SHA-256 checksum for {archive}")
        checksums.append(f"    '{archive}' = '{match[1]}'")

    download = "  $wc.downloadFile($url, $dir_path)"
    if script.count(download) != 1:
        raise ValueError(f"{installer}: expected one cargo-dist archive download")

    verification = (
        "\n  $archive_checksums = @{\n"
        + "\n".join(checksums)
        + """
  }
  $expected = $archive_checksums[$artifact_name]
  $sha256 = [System.Security.Cryptography.SHA256]::Create()
  try {
    $archive = [System.IO.File]::OpenRead($dir_path)
    try {
      $actual = [System.BitConverter]::ToString($sha256.ComputeHash($archive)).Replace("-", "")
    } finally {
      $archive.Dispose()
    }
  } finally {
    $sha256.Dispose()
  }
  if ($actual -ne $expected) {
    Remove-Item -LiteralPath $dir_path -Force
    throw "SHA-256 checksum mismatch for $artifact_name (expected $expected, got $actual)"
  }
"""
    )
    script = script.replace(download, download + "\n" + verification)
    script = script.replace(
        'Write-Information "failed to download from $url"',
        'Write-Information "failed to download from ${url}: $_"',
    )
    installer.write_text(script, encoding="utf-8", newline="\n")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    installers = sorted(args.directory.glob("*-installer.ps1"))
    if not installers:
        parser.error(f"no PowerShell installers in {args.directory}")
    for installer in installers:
        add_checksums(installer)


if __name__ == "__main__":
    main()
