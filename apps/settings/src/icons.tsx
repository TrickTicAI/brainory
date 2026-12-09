import type { ReactNode } from 'react'

/** Small line icons, drawn here so the site loads no icon font or package. */
function Icon({ size = 16, children }: { size?: number; children: ReactNode }) {
  return <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9"
    strokeLinecap="round" strokeLinejoin="round" aria-hidden="true" focusable="false">{children}</svg>
}

type Props = { size?: number }

/** The product mark: a raster image served from the site's own files, so it loads under embed/ too. */
export const BrandMark = ({ size = 26 }: Props) => <img src="./tricktic-icon.png" alt="" width={size} height={size} />

/** Memory: a head in profile with a brain inside (the ADE's Memory icon, on its 16-unit grid). */
export const MemoryIcon = ({ size = 16 }: Props) => <svg width={size} height={size} viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.5"
  strokeLinecap="round" strokeLinejoin="round" aria-hidden="true" focusable="false">
  <path d="M5.5 14.5v-2.6C3.7 10.9 2.5 9.1 2.5 6.9 2.5 3.8 5 1.5 8.1 1.5c2.9 0 5.2 2.1 5.2 4.9l1.1 2.3h-1.2v1.9c0 .8-.6 1.4-1.4 1.4h-1.3v2.5" />
  <g strokeWidth={1.1} transform="translate(7.8 6.6) scale(1.15) translate(-7.8 -6.6)">
    <path d="M6.2 8.6c-1 0-1.5-1-1-1.8-.5-.9.3-1.9 1.2-1.7.3-.8 1.6-1 2.1-.2.9-.3 1.8.5 1.5 1.4.6.7.1 1.8-.9 1.7-.3.7-1.3.8-1.7.2-.4.5-1 .5-1.2.4Z" />
    <path d="M7.8 5.6v2.6" />
  </g>
</svg>
export const SearchIcon = ({ size }: Props) => <Icon size={size}><circle cx="10.5" cy="10.5" r="6" /><path d="M15 15l5 5" /></Icon>
export const CloseIcon = ({ size }: Props) => <Icon size={size}><path d="M6 6l12 12" /><path d="M18 6L6 18" /></Icon>
export const LibraryIcon = ({ size }: Props) => <Icon size={size}><path d="M5 4v16" /><path d="M10 4v16" /><path d="M14 5l5 15" /></Icon>
export const ReviewIcon = ({ size }: Props) => <Icon size={size}><rect x="4" y="4" width="16" height="16" rx="3" /><path d="M8 12.5l3 3 5-6" /></Icon>
export const RecallIcon = ({ size }: Props) => <Icon size={size}><path d="M9 3h6" /><path d="M10 3v6l-5 9a2 2 0 0 0 1.8 3h10.4a2 2 0 0 0 1.8-3l-5-9V3" /><path d="M8 15h8" /></Icon>
export const ContextIcon = ({ size }: Props) => <Icon size={size}><path d="M12 4l8 4-8 4-8-4z" /><path d="M4 12l8 4 8-4" /><path d="M4 16l8 4 8-4" /></Icon>
export const GraphIcon = ({ size }: Props) => <Icon size={size}><circle cx="6" cy="7" r="2.5" /><circle cx="18" cy="8" r="2.5" /><circle cx="12" cy="18" r="2.5" /><path d="M8.3 7.6l7.2.2" /><path d="M7.3 9.2l3.6 6.5" /><path d="M16.8 10.2l-3.6 5.6" /></Icon>
export const PointerIcon = ({ size }: Props) => <Icon size={size}><path d="M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1" /><path d="M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1" /></Icon>
export const ProcedureIcon = ({ size }: Props) => <Icon size={size}><path d="M9 6h11" /><path d="M9 12h11" /><path d="M9 18h11" /><path d="M4 6h1" /><path d="M4 12h1" /><path d="M4 18h1" /></Icon>
export const HealthIcon = ({ size }: Props) => <Icon size={size}><path d="M3 12h4l2-6 4 12 2-6h6" /></Icon>
export const QualityIcon = ({ size }: Props) => <Icon size={size}><path d="M12 3l2.6 5.6 6 .7-4.5 4.1 1.3 6-5.4-3.1-5.4 3.1 1.3-6L3.4 9.3l6-.7z" /></Icon>
export const PrivacyIcon = ({ size }: Props) => <Icon size={size}><path d="M12 3l7 3v6c0 4.2-2.9 7.4-7 9-4.1-1.6-7-4.8-7-9V6z" /><path d="M9.5 12l2 2 3.5-4" /></Icon>
export const AgentsIcon = ({ size }: Props) => <Icon size={size}><rect x="3" y="5" width="18" height="12" rx="2" /><path d="M8 21h8" /><path d="M7 10l3 2-3 2" /><path d="M12.5 14H16" /></Icon>
export const StorageIcon = ({ size }: Props) => <Icon size={size}><ellipse cx="12" cy="6" rx="7" ry="3" /><path d="M5 6v6c0 1.7 3.1 3 7 3s7-1.3 7-3V6" /><path d="M5 12v6c0 1.7 3.1 3 7 3s7-1.3 7-3v-6" /></Icon>
export const DataIcon = ({ size }: Props) => <Icon size={size}><path d="M12 4v10" /><path d="M8 10l4 4 4-4" /><path d="M5 19h14" /></Icon>
export const OverviewIcon = ({ size }: Props) => <Icon size={size}><path d="M4 14a8 8 0 0 1 16 0" /><path d="M12 14l4-5" /><path d="M4 18h16" /></Icon>
export const AccountsIcon = ({ size }: Props) => <Icon size={size}><circle cx="8" cy="15" r="4" /><path d="M11 12l8-8" /><path d="M16 7l3 3" /></Icon>
export const ModelsIcon = ({ size }: Props) => <Icon size={size}><path d="M4 7h10" /><path d="M18 7h2" /><circle cx="16" cy="7" r="2" /><path d="M4 17h2" /><path d="M10 17h10" /><circle cx="8" cy="17" r="2" /></Icon>
export const UsageIcon = ({ size }: Props) => <Icon size={size}><path d="M5 20V10" /><path d="M12 20V4" /><path d="M19 20v-7" /></Icon>
export const HistoryIcon = ({ size }: Props) => <Icon size={size}><circle cx="12" cy="12" r="8" /><path d="M12 8v4l3 2" /></Icon>
export const CheckIcon = ({ size }: Props) => <Icon size={size}><path d="M5 12.5l4.5 4.5L19 7.5" /></Icon>
export const WarningIcon = ({ size }: Props) => <Icon size={size}><path d="M12 4l9 16H3z" /><path d="M12 10v4" /><path d="M12 17.2v.3" /></Icon>
export const InfoIcon = ({ size }: Props) => <Icon size={size}><circle cx="12" cy="12" r="8.5" /><path d="M12 11v5" /><path d="M12 7.8v.3" /></Icon>
export const RefreshIcon = ({ size }: Props) => <Icon size={size}><path d="M19 12a7 7 0 1 1-2.2-5.1" /><path d="M19 4v4h-4" /></Icon>
export const CopyIcon = ({ size }: Props) => <Icon size={size}><rect x="9" y="9" width="11" height="11" rx="2" /><path d="M5 15V6a2 2 0 0 1 2-2h8" /></Icon>
export const ExternalIcon = ({ size }: Props) => <Icon size={size}><path d="M14 5h5v5" /><path d="M19 5l-8 8" /><path d="M18 14v4a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h4" /></Icon>
export const SignOutIcon = ({ size }: Props) => <Icon size={size}><path d="M14 5H6a1 1 0 0 0-1 1v12a1 1 0 0 0 1 1h8" /><path d="M10 12h10" /><path d="M17 9l3 3-3 3" /></Icon>
export const PowerIcon = ({ size }: Props) => <Icon size={size}><path d="M12 4v8" /><path d="M7 7a7 7 0 1 0 10 0" /></Icon>
export const ArrowIcon = ({ size }: Props) => <Icon size={size}><path d="M5 12h14" /><path d="M13 6l6 6-6 6" /></Icon>
export const HomeIcon = ({ size }: Props) => <Icon size={size}><path d="M4 11l8-7 8 7" /><path d="M6 9.5V20h4.5v-5h3v5H18V9.5" /></Icon>
export const PlusIcon = ({ size }: Props) => <Icon size={size}><path d="M12 5v14" /><path d="M5 12h14" /></Icon>
export const SunIcon = ({ size }: Props) => <Icon size={size}><circle cx="12" cy="12" r="4" /><path d="M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4" /></Icon>
export const ChevronIcon = ({ size }: Props) => <Icon size={size}><path d="M6 9l6 6 6-6" /></Icon>
export const SparkIcon = ({ size }: Props) => <Icon size={size}><path d="M12 3v4M12 17v4M3 12h4M17 12h4M6 6l2.5 2.5M15.5 15.5L18 18M6 18l2.5-2.5M15.5 8.5L18 6" /></Icon>
export const BotIcon = ({ size }: Props) => <Icon size={size}><rect x="5" y="8" width="14" height="11" rx="2" /><path d="M12 4v4" /><path d="M9 13h.01M15 13h.01" /><path d="M9.5 16h5" /></Icon>
export const ClockIcon = ({ size }: Props) => <Icon size={size}><circle cx="12" cy="12" r="8.5" /><path d="M12 7.5V12l3 2" /></Icon>
export const PinIcon = ({ size }: Props) => <Icon size={size}><path d="M12 17v5" /><path d="M5 17h14l-2-4V5H7v8z" /></Icon>
export const EditIcon = ({ size }: Props) => <Icon size={size}><path d="M4 20h4L19 9l-4-4L4 16z" /><path d="M14 6l4 4" /></Icon>
export const ArchiveIcon = ({ size }: Props) => <Icon size={size}><rect x="3" y="5" width="18" height="4" rx="1" /><path d="M5 9v10h14V9" /><path d="M10 13h4" /></Icon>
export const MergeIcon = ({ size }: Props) => <Icon size={size}><path d="M6 3v6a6 6 0 0 0 6 6h6" /><path d="M15 12l3 3-3 3" /><path d="M6 21v-6" /></Icon>
export const PlayIcon = ({ size }: Props) => <Icon size={size}><path d="M7 5v14l11-7z" /></Icon>
export const ListIcon = ({ size }: Props) => <Icon size={size}><path d="M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01" /></Icon>
export const FitIcon = ({ size }: Props) => <Icon size={size}><path d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5" /></Icon>
export const ZoomInIcon = ({ size }: Props) => <Icon size={size}><circle cx="11" cy="11" r="7" /><path d="M21 21l-4.3-4.3M11 8v6M8 11h6" /></Icon>
export const ZoomOutIcon = ({ size }: Props) => <Icon size={size}><circle cx="11" cy="11" r="7" /><path d="M21 21l-4.3-4.3M8 11h6" /></Icon>
export const LinkOutIcon = ({ size }: Props) => <Icon size={size}><path d="M14 4h6v6" /><path d="M20 4l-9 9" /><path d="M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5" /></Icon>
