package com.otpfromphone.bluetooth

import android.app.Activity
import com.android.billingclient.api.BillingClient
import com.android.billingclient.api.BillingClientStateListener
import com.android.billingclient.api.BillingFlowParams
import com.android.billingclient.api.BillingResult
import com.android.billingclient.api.ConsumeParams
import com.android.billingclient.api.PendingPurchasesParams
import com.android.billingclient.api.ProductDetails
import com.android.billingclient.api.Purchase
import com.android.billingclient.api.PurchasesUpdatedListener
import com.android.billingclient.api.QueryProductDetailsParams
import com.android.billingclient.api.QueryPurchasesParams

/**
 * Optional tips through Google Play Billing. The tips are one-time products set up in Play Console
 * ([PRODUCT_IDS]); they are consumed straight after purchase so the same tip can be given again,
 * and nothing in the app depends on them.
 *
 * When Play has no such products (a build installed outside Google Play, or the products are not
 * set up yet), [onProducts] is never called and the tip jar stays hidden.
 */
class TipJar(
    private val activity: Activity,
    private val onProducts: (List<ProductDetails>) -> Unit,
    private val onThanks: () -> Unit,
    private val onPending: () -> Unit,
) : PurchasesUpdatedListener {

    companion object {
        /** One-time products to create in Play Console (Monetize > Products > In-app products). */
        val PRODUCT_IDS = listOf("tip_small", "tip_medium", "tip_large")
    }

    private val client = BillingClient.newBuilder(activity)
        .setListener(this)
        .enablePendingPurchases(PendingPurchasesParams.newBuilder().enableOneTimeProducts().build())
        .enableAutoServiceReconnection()
        .build()

    fun start() {
        client.startConnection(object : BillingClientStateListener {
            override fun onBillingSetupFinished(result: BillingResult) {
                if (result.responseCode != BillingClient.BillingResponseCode.OK) {
                    UiLog.d("tip jar unavailable: ${result.debugMessage}")
                    return
                }
                queryProducts()
                consumeLeftovers()
            }

            override fun onBillingServiceDisconnected() {
                // enableAutoServiceReconnection() reconnects on the next call.
            }
        })
    }

    fun end() = client.endConnection()

    fun buy(product: ProductDetails) {
        val params = BillingFlowParams.newBuilder()
            .setProductDetailsParamsList(
                listOf(BillingFlowParams.ProductDetailsParams.newBuilder().setProductDetails(product).build())
            )
            .build()
        val r = client.launchBillingFlow(activity, params)
        if (r.responseCode != BillingClient.BillingResponseCode.OK) UiLog.d("tip purchase not started: ${r.debugMessage}")
    }

    private fun queryProducts() {
        val products = PRODUCT_IDS.map {
            QueryProductDetailsParams.Product.newBuilder()
                .setProductId(it)
                .setProductType(BillingClient.ProductType.INAPP)
                .build()
        }
        val params = QueryProductDetailsParams.newBuilder().setProductList(products).build()
        client.queryProductDetailsAsync(params) { result, details ->
            if (result.responseCode != BillingClient.BillingResponseCode.OK) {
                UiLog.d("tip products not loaded: ${result.debugMessage}")
                return@queryProductDetailsAsync
            }
            val list = details.productDetailsList
                .sortedBy { it.oneTimePurchaseOfferDetails?.priceAmountMicros ?: Long.MAX_VALUE }
            if (list.isNotEmpty()) activity.runOnUiThread { onProducts(list) }
        }
    }

    override fun onPurchasesUpdated(result: BillingResult, purchases: MutableList<Purchase>?) {
        when (result.responseCode) {
            BillingClient.BillingResponseCode.OK -> purchases.orEmpty().forEach { handle(it, thank = true) }
            BillingClient.BillingResponseCode.USER_CANCELED -> {}
            else -> UiLog.d("tip purchase failed: ${result.debugMessage}")
        }
    }

    private fun handle(p: Purchase, thank: Boolean) {
        when (p.purchaseState) {
            Purchase.PurchaseState.PURCHASED -> consume(p, thank)
            // Cash and some other methods complete later; consumeLeftovers() finishes them then.
            Purchase.PurchaseState.PENDING -> if (thank) activity.runOnUiThread(onPending)
            else -> {}
        }
    }

    /** Consuming also acknowledges, which Play requires within 3 days or it refunds the tip. */
    private fun consume(p: Purchase, thank: Boolean) {
        val params = ConsumeParams.newBuilder().setPurchaseToken(p.purchaseToken).build()
        client.consumeAsync(params) { result, _ ->
            if (result.responseCode == BillingClient.BillingResponseCode.OK) {
                UiLog.d("tip received: ${p.products.joinToString()}")
                if (thank) activity.runOnUiThread(onThanks)
            } else {
                UiLog.d("tip not consumed yet: ${result.debugMessage}") // retried on the next start
            }
        }
    }

    /** Tips that completed while the app was closed (pending payments, or a crash before consuming). */
    private fun consumeLeftovers() {
        val params = QueryPurchasesParams.newBuilder().setProductType(BillingClient.ProductType.INAPP).build()
        client.queryPurchasesAsync(params) { result, purchases ->
            if (result.responseCode == BillingClient.BillingResponseCode.OK) {
                purchases.forEach { handle(it, thank = false) }
            }
        }
    }
}
