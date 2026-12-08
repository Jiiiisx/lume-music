import React, { useEffect, useRef, useState } from 'react';
import { Modal, Pressable, StyleSheet, Text, View } from 'react-native';
import { SafeAreaView } from 'react-native-safe-area-context';
import { Ionicons } from '@expo/vector-icons';
import { CameraView, useCameraPermissions, type BarcodeScanningResult } from 'expo-camera';
import * as Haptics from 'expo-haptics';
import { LumeTheme } from '../theme';

interface QrScannerModalProps {
  visible: boolean;
  onClose: () => void;
  onScanned: (rawCode: string) => void;
}

export function QrScannerModal({ visible, onClose, onScanned }: QrScannerModalProps) {
  const [permission, requestPermission] = useCameraPermissions();
  const [errorHint, setErrorHint] = useState<string | null>(null);
  const lockedRef = useRef(false);

  useEffect(() => {
    if (visible) {
      lockedRef.current = false;
      setErrorHint(null);
      if (!permission?.granted && permission?.canAskAgain !== false) {
        void requestPermission();
      }
    }
  }, [visible, permission?.granted, permission?.canAskAgain, requestPermission]);

  const handleBarcode = (result: BarcodeScanningResult) => {
    if (lockedRef.current) return;
    const raw = (result.data ?? '').trim();
    if (!raw.startsWith('lume-sync-v1:')) {
      setErrorHint('QR tidak dikenali. Arahkan kamera ke QR Code di Lume Music Desktop → Settings.');
      return;
    }
    lockedRef.current = true;
    void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success);
    onScanned(raw);
  };

  return (
    <Modal visible={visible} animationType="slide" presentationStyle="fullScreen" onRequestClose={onClose}>
      <View style={styles.root}>
        {permission?.granted ? (
          <CameraView
            style={StyleSheet.absoluteFill}
            facing="back"
            barcodeScannerSettings={{ barcodeTypes: ['qr'] }}
            onBarcodeScanned={handleBarcode}
          />
        ) : (
          <View style={styles.permissionBox}>
            <Ionicons name="camera-outline" size={44} color={LumeTheme.textSecondary} />
            <Text style={styles.permTitle}>Izin Kamera Diperlukan</Text>
            <Text style={styles.permDesc}>
              Izinkan akses kamera untuk memindai QR Code Sync Key dari Lume Music Desktop.
            </Text>
            <Pressable onPress={() => void requestPermission()} style={styles.permBtn}>
              <Text style={styles.permBtnText}>Izinkan Kamera</Text>
            </Pressable>
          </View>
        )}

        <SafeAreaView style={styles.overlay} pointerEvents="box-none">
          <View style={styles.topBar}>
            <Pressable onPress={onClose} style={styles.closeBtn} hitSlop={10}>
              <Ionicons name="close" size={22} color="#FFFFFF" />
            </Pressable>
            <Text style={styles.headerTitle}>Scan QR Sync Key</Text>
            <View style={{ width: 40 }} />
          </View>

          {permission?.granted && (
            <View style={styles.frameWrap} pointerEvents="none">
              <View style={styles.scanFrame} />
              <Text style={styles.hintText}>
                Arahkan ke QR Code di Lume Music Desktop (Settings → Cloud Playlist Sync)
              </Text>
              {errorHint && <Text style={styles.errorText}>{errorHint}</Text>}
            </View>
          )}
        </SafeAreaView>
      </View>
    </Modal>
  );
}

const styles = StyleSheet.create({
  root: {
    flex: 1,
    backgroundColor: '#07090E',
  },
  overlay: {
    flex: 1,
    justifyContent: 'space-between',
    paddingHorizontal: 18,
    paddingBottom: 42,
  },
  topBar: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    paddingTop: 8,
  },
  closeBtn: {
    width: 40,
    height: 40,
    borderRadius: 20,
    backgroundColor: 'rgba(0, 0, 0, 0.55)',
    borderWidth: 1,
    borderColor: 'rgba(255, 255, 255, 0.22)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  headerTitle: {
    color: '#FFFFFF',
    fontSize: 16,
    fontWeight: '800',
  },
  frameWrap: {
    flex: 1,
    alignItems: 'center',
    justifyContent: 'center',
    gap: 18,
  },
  scanFrame: {
    width: 248,
    height: 248,
    borderRadius: 26,
    borderWidth: 2.5,
    borderColor: '#FFFFFF',
    backgroundColor: 'rgba(255, 255, 255, 0.04)',
  },
  hintText: {
    color: '#FFFFFF',
    fontSize: 13.5,
    fontWeight: '600',
    textAlign: 'center',
    paddingHorizontal: 20,
    paddingVertical: 10,
    borderRadius: 14,
    backgroundColor: 'rgba(0, 0, 0, 0.62)',
    overflow: 'hidden',
  },
  errorText: {
    color: '#FCA5A5',
    fontSize: 12.5,
    fontWeight: '600',
    textAlign: 'center',
    paddingHorizontal: 16,
    paddingVertical: 8,
    borderRadius: 12,
    backgroundColor: 'rgba(127, 29, 29, 0.72)',
    overflow: 'hidden',
  },
  permissionBox: {
    flex: 1,
    alignItems: 'center',
    justifyContent: 'center',
    paddingHorizontal: 32,
    gap: 12,
  },
  permTitle: {
    color: '#FFFFFF',
    fontSize: 18,
    fontWeight: '800',
  },
  permDesc: {
    color: LumeTheme.textSecondary,
    fontSize: 13.5,
    textAlign: 'center',
    lineHeight: 20,
  },
  permBtn: {
    marginTop: 8,
    backgroundColor: '#FFFFFF',
    borderRadius: 999,
    paddingHorizontal: 24,
    height: 44,
    alignItems: 'center',
    justifyContent: 'center',
  },
  permBtnText: {
    color: LumeTheme.inkDark,
    fontSize: 14,
    fontWeight: '800',
  },
});
