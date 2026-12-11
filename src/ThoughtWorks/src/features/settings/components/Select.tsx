import { Select as HostSelect } from "dishui/host";
import { useIconRowHeight } from "@/ui/iconAppearance";

/** Settings choices follow the same live icon-theme density as the navigation trees. */
export function Select<V extends string = string>(props: Parameters<typeof HostSelect<V>>[0]) {
  const iconRowHeight = useIconRowHeight();
  return <HostSelect<V> {...props} rowHeight={props.rowHeight ?? iconRowHeight ?? 24} />;
}
