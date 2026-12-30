import {
  Avatar,
  Box,
  Button,
  HStack,
  Modal,
  ModalBody,
  ModalCloseButton,
  ModalContent,
  ModalFooter,
  ModalHeader,
  ModalOverlay,
  ModalProps,
  Select,
  Tag,
  Text,
  VStack,
} from "@chakra-ui/react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { BeatLoader } from "react-spinners";
import { OptionItem } from "@/components/common/option-item";
import { useLauncherConfig } from "@/contexts/config";
import { ModLoaderType } from "@/enums/instance";
import { DependencyType, OtherResourceSource } from "@/enums/resource";
import { InstanceSummary } from "@/models/instance/misc";
import {
  OtherResourceDependency,
  OtherResourceFileInfo,
  OtherResourceInfo,
} from "@/models/resource";
import { ResourceService } from "@/services/resource";
import {
  applyInstalledDependencyFiles,
  enabledInstalledSha1s,
  retrieveInstalledModFiles,
} from "@/utils/installed-dependencies";
import {
  DependencyPlan,
  DependencyPlanRow,
  requiredDependencyBatch,
  resolveRequiredDependencies,
} from "@/utils/resource-dependencies";

interface AlertResourceDependencyModalProps extends Omit<
  ModalProps,
  "children"
> {
  resource: OtherResourceInfo;
  file: OtherResourceFileInfo;
  directory: string;
  instance?: InstanceSummary;
  versions: string[];
  loaders: ModLoaderType[];
  initialVersion?: string;
  initialLoader?: ModLoaderType;
  onOpenDependency: (resource: OtherResourceInfo) => void;
  onQueue: (rows: DependencyPlanRow[]) => Promise<boolean>;
}

export default function AlertResourceDependencyModal({
  resource,
  file,
  directory,
  instance,
  versions,
  loaders,
  initialVersion,
  initialLoader,
  onOpenDependency,
  onQueue,
  ...modalProps
}: AlertResourceDependencyModalProps) {
  const { t } = useTranslation();
  const { config } = useLauncherConfig();
  const color = config.appearance.theme.primaryColor;
  const y = useRef(0);
  const [gameVersion, setGameVersion] = useState(
    instance?.version ||
      initialVersion ||
      (versions.length === 1 ? versions[0] : "")
  );
  const [loader, setLoader] = useState<ModLoaderType | "">(
    instance?.modLoader.loaderType ||
      initialLoader ||
      (loaders.length === 1 ? loaders[0] : "")
  );
  const [plan, setPlan] = useState<DependencyPlan | null>(null);
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [submitting, setSubmitting] = useState(false);
  const inFlight = useRef(false);
  const other = file.dependencies.filter(
    (d) => d.relation !== DependencyType.Required
  );
  const targetOK = Boolean(
    gameVersion &&
    loader &&
    loader !== ModLoaderType.Unknown &&
    versions.includes(gameVersion) &&
    loaders.includes(loader as ModLoaderType)
  );
  useEffect(() => {
    const abort = new AbortController();
    setFailed(false);
    setPlan(null);
    if (!targetOK || !loader || !resource.source) return;
    (async () => {
      const localFiles =
        instance &&
        file.dependencies.some((d) => d.relation === DependencyType.Required)
          ? await retrieveInstalledModFiles(instance.id, abort.signal)
          : undefined;
      if (abort.signal.aborted) return;
      const next = await resolveRequiredDependencies({
        resource,
        file,
        source: resource.source as OtherResourceSource,
        gameVersion,
        loader,
        installedSha1: localFiles
          ? enabledInstalledSha1s(localFiles)
          : undefined,
        signal: abort.signal,
      });
      if (!abort.signal.aborted)
        setPlan(
          localFiles ? applyInstalledDependencyFiles(next, localFiles) : next
        );
    })().catch(() => {
      if (!abort.signal.aborted) setFailed(true);
    });
    return () => abort.abort();
  }, [resource, file, instance, targetOK, gameVersion, loader, attempt]);
  const openOther = async (dep: OtherResourceDependency) => {
    if (dep.resource) {
      onOpenDependency(dep.resource);
      return;
    }
    if (!resource.source) return;
    const result = await ResourceService.fetchRemoteResourceById(
      resource.source,
      dep.resourceId
    );
    if (result.status === "success") onOpenDependency(result.data);
  };
  const batch = requiredDependencyBatch(plan);
  const ready = plan?.rows.filter((row) => row.status === "ready") || [];
  const submit = async (rows: DependencyPlanRow[]) => {
    if (inFlight.current) return;
    inFlight.current = true;
    setSubmitting(true);
    try {
      await onQueue(rows);
    } finally {
      inFlight.current = false;
      setSubmitting(false);
    }
  };
  const displayName = (item: OtherResourceInfo) =>
    config.general.general.language === "zh-Hans" &&
    config.general.functionality.resourceTranslation &&
    item.translatedName
      ? `${item.translatedName} | ${item.name}`
      : item.name;
  return (
    <Modal
      portalProps={{ appendToParentPortal: false }}
      motionPreset="none"
      scrollBehavior="inside"
      size={{ base: "xl", lg: "2xl" }}
      returnFocusOnClose={false}
      {...modalProps}
      closeOnEsc={!submitting}
      closeOnOverlayClick={!submitting}
    >
      <ModalOverlay />
      <ModalContent maxH="calc(100vh - 2rem)" my={4}>
        <ModalHeader>{t("DependencyPlan.title")}</ModalHeader>
        <ModalCloseButton isDisabled={submitting} />
        <ModalBody
          minH={0}
          overflowY="auto"
          overscrollBehaviorY="contain"
          pointerEvents={submitting ? "none" : undefined}
          aria-busy={submitting}
          onScroll={(e) => {
            y.current = e.currentTarget.scrollTop;
          }}
          ref={(n) => {
            if (n) n.scrollTop = y.current;
          }}
        >
          <VStack align="stretch" spacing={3}>
            <Box borderWidth="1px" borderRadius="md" px={3} py={2}>
              <OptionItem
                title={displayName(resource)}
                titleExtra={
                  <Tag size="sm" colorScheme={color}>
                    {t("DependencyPlan.main")}
                  </Tag>
                }
                description={file.fileName}
                prefixElement={
                  <Avatar
                    size="sm"
                    src={resource.iconSrc}
                    name={resource.name}
                    borderRadius="md"
                  />
                }
              />
              <Text
                fontSize="xs"
                mt={2}
                className="secondary-text"
                wordBreak="break-all"
              >
                {t("DependencyPlan.destination")}：{directory}
              </Text>
            </Box>
            <HStack spacing={2} flexWrap="wrap">
              <Text fontSize="sm" fontWeight="semibold">
                {t("DependencyPlan.target")}
              </Text>
              {instance ? (
                <Tag>
                  {instance.version} · {instance.modLoader.loaderType}
                </Tag>
              ) : (
                <>
                  <Select
                    aria-label="Minecraft"
                    size="xs"
                    w="auto"
                    value={gameVersion}
                    onChange={(e) => {
                      setPlan(null);
                      setGameVersion(e.target.value);
                    }}
                    placeholder={!gameVersion ? "Minecraft" : undefined}
                  >
                    {versions.map((v) => (
                      <option key={v}>{v}</option>
                    ))}
                  </Select>
                  <Select
                    aria-label="Mod loader"
                    size="xs"
                    w="auto"
                    value={loader}
                    onChange={(e) => {
                      setPlan(null);
                      setLoader(e.target.value as ModLoaderType);
                    }}
                    placeholder={!loader ? "Mod loader" : undefined}
                  >
                    {loaders.map((v) => (
                      <option key={v}>{v}</option>
                    ))}
                  </Select>
                </>
              )}
            </HStack>
            <Text fontSize="sm" fontWeight="semibold">
              {t("DependencyPlan.required")}
            </Text>
            {!targetOK && (
              <Text fontSize="sm" color="orange.500">
                {t(
                  instance
                    ? "DependencyPlan.blocked"
                    : "DependencyPlan.chooseTarget"
                )}
              </Text>
            )}
            {targetOK && !plan && !failed && (
              <HStack>
                <BeatLoader size={6} color="gray" />
                <Text fontSize="sm">{t("DependencyPlan.loading")}</Text>
              </HStack>
            )}
            {failed && (
              <HStack>
                <Text fontSize="sm">{t("DependencyPlan.genericError")}</Text>
                <Button size="xs" onClick={() => setAttempt((n) => n + 1)}>
                  {t("DependencyPlan.retry")}
                </Button>
              </HStack>
            )}
            {plan && (
              <>
                <Text fontSize="xs" className="secondary-text">
                  {t("DependencyPlan.summary", {
                    count: plan.rows.length,
                    gameVersion,
                    loader,
                  })}
                </Text>
                {plan.rows.length === 0 && (
                  <Text fontSize="sm">{t("DependencyPlan.noRequired")}</Text>
                )}
                {plan.rows.map((row) => (
                  <Box key={row.resourceId} borderBottomWidth="1px" pb={2}>
                    <OptionItem
                      title={
                        row.resource
                          ? displayName(row.resource)
                          : row.resourceId
                      }
                      titleExtra={
                        <Tag
                          size="sm"
                          colorScheme={
                            row.status === "unresolved"
                              ? "orange"
                              : row.status === "installed"
                                ? "green"
                                : color
                          }
                        >
                          {t("DependencyPlan." + row.status)}
                        </Tag>
                      }
                      description={
                        <VStack align="start" spacing={0}>
                          <Text fontSize="xs" overflowWrap="anywhere">
                            {row.reason || row.file?.fileName}
                          </Text>
                          {row.requiredBy.length > 0 && (
                            <Text fontSize="xs" className="secondary-text">
                              {t("DependencyPlan.parent", {
                                name: row.requiredBy
                                  .map((id) =>
                                    id === resource.id || id === file.resourceId
                                      ? resource.name
                                      : plan.rows.find(
                                          (r) => r.resourceId === id
                                        )?.resource?.name || id
                                  )
                                  .join(", "),
                              })}
                            </Text>
                          )}
                        </VStack>
                      }
                      prefixElement={
                        <Avatar
                          size="sm"
                          src={row.resource?.iconSrc}
                          name={row.resource?.name || row.resourceId}
                          borderRadius="md"
                        />
                      }
                      isFullClickZone={Boolean(row.resource)}
                      onClick={() => {
                        if (row.resource) onOpenDependency(row.resource);
                      }}
                    />
                  </Box>
                ))}
                {!plan.complete && (
                  <Text fontSize="sm" color="orange.500">
                    {t("DependencyPlan.blocked")}
                  </Text>
                )}
              </>
            )}
            {other.length > 0 && (
              <>
                <Text fontSize="sm" fontWeight="semibold">
                  {t("DependencyPlan.optional")}
                </Text>
                {other.map((d, i) => (
                  <OptionItem
                    key={d.resourceId + i}
                    title={d.resource ? displayName(d.resource) : d.resourceId}
                    titleExtra={
                      <Tag size="sm">
                        {t(
                          "AlertResourceDependencyModal.dependencyType." +
                            d.relation
                        )}
                      </Tag>
                    }
                    isFullClickZone
                    onClick={() => void openOther(d)}
                  />
                ))}
              </>
            )}
          </VStack>
        </ModalBody>
        <ModalFooter flexWrap="wrap" gap={2} flexShrink={0}>
          <Button
            variant="ghost"
            onClick={modalProps.onClose}
            isDisabled={submitting}
          >
            {t("AlertResourceDependencyModal.button.cancel")}
          </Button>
          <Button
            variant="outline"
            isDisabled={submitting}
            onClick={() => void submit([])}
          >
            {t("DependencyPlan.onlyMain")}
          </Button>
          <Button
            colorScheme={color}
            isLoading={submitting}
            isDisabled={!targetOK || !batch}
            onClick={() => {
              if (targetOK && batch) void submit(batch);
            }}
          >
            {t("DependencyPlan.batch", { count: 1 + ready.length })}
          </Button>
        </ModalFooter>
      </ModalContent>
    </Modal>
  );
}
