<#
.SYNOPSIS
  Check the MSI's icon references without building it. The shared packaging lint runs this file.

.DESCRIPTION
  Windows Installer caches an Icon under its Id, and the Id of an advertised shortcut's icon must
  have the extension of the shortcut's target. ICE50 doesn't catch an .ico Id on a shortcut to an
  .exe, and WiX builds it without a warning (issue #6402).
#>
param([string] $WxsPath = (Join-Path $PSScriptRoot 'lightcraft.wxs'))
$ErrorActionPreference = 'Stop'
[xml] $wxs = Get-Content -LiteralPath $WxsPath -Raw
$ns = [Xml.XmlNamespaceManager]::new($wxs.NameTable)
$ns.AddNamespace('w', 'http://wixtoolset.org/schemas/v4/wxs')
$icons = @($wxs.SelectNodes('//w:Icon', $ns) | ForEach-Object { $_.GetAttribute('Id') })

foreach ($shortcut in $wxs.SelectNodes('//w:Shortcut[@Advertise="yes"]', $ns)) {
  $id = $shortcut.GetAttribute('Id')
  $icon = $shortcut.GetAttribute('Icon')
  if ($icon -cnotin $icons) { throw "Advertised shortcut '$id' uses the icon '$icon', which no Icon element defines." }
  # Source has Windows separators, and the lint runs on Linux: take the extension from the text.
  $target = $shortcut.ParentNode.GetAttribute('Source')
  if ([IO.Path]::GetExtension($icon) -ne [IO.Path]::GetExtension(($target -split '[\\/]')[-1])) {
    throw "Advertised shortcut '$id': the Icon Id '$icon' must have the same extension as its target '$target'."
  }
}

$arp = $wxs.SelectSingleNode('//w:Property[@Id="ARPPRODUCTICON"]', $ns)
if ($arp -and $arp.GetAttribute('Value') -cnotin $icons) {
  throw "ARPPRODUCTICON uses the icon '$($arp.GetAttribute('Value'))', which no Icon element defines."
}
Write-Output 'Windows installer icon references ok'
